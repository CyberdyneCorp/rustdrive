//! The router contract (T4): one shard without a directory takes every tenant; with a
//! directory, each tenant reaches the shard its placement names, bound to its epoch, and a
//! tenant whose shard is unknown or not served gets `shard_unavailable`.
//!
//! The gate's side of routing (W2-GATE: T5, T6, T23): a shard that refuses the tenant is
//! retried once on the shard a fresh placement names; a shard whose connections fail three
//! times in a row fails fast for five seconds and is then probed again.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use rustdrive_domain::shard::{
    Placement, PlacementEpoch, PlacementState, RoutingKeyKind, Shard, ShardId,
};
use rustdrive_domain::{OrgId, TenantId};
use uuid::Uuid;

use crate::ErrorCode;
use crate::error::AppError;
use crate::fakes::FakeWorld;
use crate::fakes::tenant_directory::FakeTenantDirectory;
use crate::metrics::testing::recorded;
use crate::ports::tenant_directory::TenantDirectory;
use crate::tenancy::{
    DirectoryCache, OPEN_FOR, ROUTING_CACHE_REQUESTS, ROUTING_RETRIES, ShardServices,
    TenantBinding, TenantPorts, TenantRouter, TenantServices,
};
use crate::uow::{ReadConsistency, Tx, UnitOfWork};
use crate::usecases::Services;

/// Records every binding and hands out the shard's own unit of work.
#[derive(Debug)]
struct Recording {
    uow: Arc<dyn UnitOfWork>,
    bound: Mutex<Vec<(TenantId, PlacementEpoch)>>,
}

impl TenantBinding for Recording {
    fn bind(&self, tenant: TenantId, epoch: PlacementEpoch) -> Arc<dyn UnitOfWork> {
        let mut bound = self.bound.lock().unwrap_or_else(PoisonError::into_inner);
        bound.push((tenant, epoch));
        self.uow.clone()
    }
}

/// A shard's gate, as `rustdrive_enter_tenant` keeps it: the tenants the shard holds, whether
/// its database answers at all, and how many transactions reached it.
#[derive(Debug, Default)]
struct Gate {
    resident: Mutex<BTreeSet<TenantId>>,
    down: AtomicBool,
    attempts: AtomicU32,
}

impl Gate {
    fn hold(&self, tenant: TenantId) {
        self.resident.lock().unwrap().insert(tenant);
    }

    fn release(&self, tenant: TenantId) {
        self.resident.lock().unwrap().remove(&tenant);
    }

    fn set_down(&self, down: bool) {
        self.down.store(down, Ordering::SeqCst);
    }

    fn attempts(&self) -> u32 {
        self.attempts.load(Ordering::SeqCst)
    }

    /// What the gate answers for `tenant`: the database down, or the tenant not held here.
    fn enter(&self, tenant: TenantId) -> Result<(), AppError> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        if self.down.load(Ordering::SeqCst) {
            return Err(AppError::unavailable("the database is unavailable"));
        }
        if !self.resident.lock().unwrap().contains(&tenant) {
            return Err(AppError::tenant_not_here());
        }
        Ok(())
    }
}

/// A shard's binding through its [`Gate`], over the shard's fake unit of work.
#[derive(Debug)]
struct Gated {
    uow: Arc<dyn UnitOfWork>,
    gate: Arc<Gate>,
}

impl TenantBinding for Gated {
    fn bind(&self, tenant: TenantId, _epoch: PlacementEpoch) -> Arc<dyn UnitOfWork> {
        Arc::new(GatedUow {
            uow: self.uow.clone(),
            gate: self.gate.clone(),
            tenant,
        })
    }
}

#[derive(Debug)]
struct GatedUow {
    uow: Arc<dyn UnitOfWork>,
    gate: Arc<Gate>,
    tenant: TenantId,
}

#[async_trait]
impl UnitOfWork for GatedUow {
    async fn begin(&self) -> Result<Box<dyn Tx>, AppError> {
        self.gate.enter(self.tenant)?;
        self.uow.begin().await
    }
}

/// Keeps the unit of work each tenant's services were rebuilt over.
#[derive(Debug, Default)]
struct KeptPorts {
    uow: Mutex<Option<Arc<dyn UnitOfWork>>>,
}

impl TenantPorts for KeptPorts {
    fn rebind(&self, services: &mut Services) {
        *self.uow.lock().unwrap() = Some(services.uow.clone());
    }
}

fn shard(id: &str) -> ShardId {
    ShardId::parse(id).unwrap()
}

/// The error a transaction of `services` begins with.
async fn refused(services: &TenantServices) -> AppError {
    services.uow.begin().await.err().expect("refused")
}

fn tenant(n: u128) -> TenantId {
    TenantId::from_uuid(Uuid::from_u128(n))
}

fn placement(t: TenantId, on: &str, epoch: i64) -> Placement {
    Placement {
        tenant: t,
        org: OrgId::new(format!("org-{t}")),
        short_id: rustdrive_domain::shard::short_id_for(t),
        shard: shard(on),
        epoch: PlacementEpoch(epoch),
        state: PlacementState::Active,
    }
}

struct TwoShards {
    router: TenantRouter,
    directory: Arc<FakeTenantDirectory>,
    s1_binding: Arc<Recording>,
}

/// Shards `s0` and `s1` (only `s1` records its bindings), routed by a fake catalog.
fn two_shards() -> TwoShards {
    let (w0, w1) = (FakeWorld::new(), FakeWorld::new());
    let s1_binding = Arc::new(Recording {
        uow: w1.services.uow.clone(),
        bound: Mutex::default(),
    });
    let shards = [
        ShardServices::unbound(shard("s0"), w0.services.clone()),
        ShardServices::new(shard("s1"), w1.services.clone(), s1_binding.clone()),
    ];
    let directory = Arc::new(FakeTenantDirectory::new(w0.ids.clone()));
    for id in ["s0", "s1"] {
        directory.add_shard(Shard::open(shard(id)));
    }
    let router = TenantRouter::new(shards, directory.clone());
    TwoShards {
        router,
        directory,
        s1_binding,
    }
}

/// Shards `s0` and `s1` behind gates, routed through a placement cache over a fake catalog.
struct GatedShards {
    router: TenantRouter,
    directory: Arc<FakeTenantDirectory>,
    gates: [Arc<Gate>; 2],
    ports: Arc<KeptPorts>,
}

impl GatedShards {
    fn new() -> Self {
        let worlds = [FakeWorld::new(), FakeWorld::new()];
        let gates: [Arc<Gate>; 2] = Default::default();
        let ports = Arc::new(KeptPorts::default());
        let shards = ["s0", "s1"].into_iter().enumerate().map(|(i, id)| {
            let binding = Gated {
                uow: worlds[i].services.uow.clone(),
                gate: gates[i].clone(),
            };
            ShardServices::new(shard(id), worlds[i].services.clone(), Arc::new(binding))
                .with_ports(ports.clone())
        });
        let directory = Arc::new(FakeTenantDirectory::new(worlds[0].ids.clone()));
        for id in ["s0", "s1"] {
            directory.add_shard(Shard::open(shard(id)));
        }
        let cache = DirectoryCache::new(directory.clone());
        let router = TenantRouter::cached(shards.collect::<Vec<_>>(), cache);
        Self {
            router,
            directory,
            gates,
            ports,
        }
    }

    /// `t` placed on `on` and held by that shard's gate only.
    fn place(&self, t: TenantId, on: usize, epoch: i64) {
        self.directory
            .put_placement(placement(t, ["s0", "s1"][on], epoch));
        self.gates[on].hold(t);
        self.gates[1 - on].release(t);
    }

    fn attempts(&self) -> [u32; 2] {
        [self.gates[0].attempts(), self.gates[1].attempts()]
    }
}

#[tokio::test]
async fn one_shard_without_a_directory_takes_every_tenant() {
    let world = FakeWorld::new();
    let router = TenantRouter::single(world.services.clone());
    for t in [world.tenant(), world.other_tenant()] {
        let services = router.services(t).await.unwrap();
        assert_eq!(services.shard(), &ShardId::single());
        assert_eq!(services.tenant(), Some(t));
        assert!(Arc::ptr_eq(&services.uow, &world.services.uow), "unbound");
    }
    let by_key = router.route(RoutingKeyKind::ShareLink, "ab").await.unwrap();
    let by_key = by_key.expect("the only shard answers every key");
    assert_eq!(
        (by_key.shard(), by_key.tenant()),
        (&ShardId::single(), None)
    );
    assert_eq!(router.shards().count(), 1);
}

#[tokio::test]
async fn each_tenant_reaches_its_placements_shard_bound_to_its_epoch() {
    let h = two_shards();
    let (a, b) = (tenant(1), tenant(2));
    h.directory.put_placement(placement(a, "s0", 1));
    h.directory.put_placement(placement(b, "s1", 3));
    assert_eq!(h.router.services(a).await.unwrap().shard(), &shard("s0"));
    let services = h.router.services(b).await.unwrap();
    assert_eq!(
        (services.shard(), services.tenant()),
        (&shard("s1"), Some(b))
    );
    let bound = h.s1_binding.bound.lock().unwrap().clone();
    assert_eq!(bound, [(b, PlacementEpoch(3))]);
}

#[tokio::test]
async fn an_unplaced_tenant_or_an_unserved_shard_is_unavailable() {
    let h = two_shards();
    let unplaced = h.router.services(tenant(9)).await.unwrap_err();
    assert_eq!(unplaced.code(), ErrorCode::ShardUnavailable);
    assert!(unplaced.retry_after().is_some());
    h.directory.add_shard(Shard::open(shard("s7")));
    h.directory.put_placement(placement(tenant(3), "s7", 1));
    let unserved = h.router.services(tenant(3)).await.unwrap_err();
    assert_eq!(unserved.code(), ErrorCode::ShardUnavailable);
    assert!(h.router.shard(&shard("s7")).is_none());
}

#[tokio::test]
async fn a_catalog_outage_is_passed_on_not_guessed() {
    let h = two_shards();
    h.directory.put_placement(placement(tenant(1), "s1", 1));
    h.directory.set_unavailable(true);
    let err = h.router.services(tenant(1)).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
}

#[tokio::test]
async fn keys_route_to_their_tenants_shard_and_unknown_keys_to_none() {
    let h = two_shards();
    let b = tenant(2);
    h.directory.put_placement(placement(b, "s1", 1));
    let key = "ab".repeat(32);
    h.directory
        .reserve_route(RoutingKeyKind::ShareLink, &key, b)
        .await
        .unwrap();
    let routed = h.router.route(RoutingKeyKind::ShareLink, &key).await;
    let routed = routed.unwrap().expect("a known key");
    assert_eq!((routed.shard(), routed.tenant()), (&shard("s1"), Some(b)));
    let unknown = "cd".repeat(32);
    let unknown = h.router.route(RoutingKeyKind::ShareLink, &unknown).await;
    assert!(unknown.unwrap().is_none());
}

/// The cache says `s0`, `s0`'s residency says the tenant left, and the catalog says `s1`: the
/// refused transaction is begun once more on `s1`, and the request stays there.
#[tokio::test]
async fn a_stale_placement_is_retried_once_on_the_shard_the_catalog_names() {
    let h = GatedShards::new();
    let t = tenant(1);
    h.place(t, 0, 1);
    let services = h.router.services(t).await.unwrap();
    assert_eq!(services.shard(), &shard("s0"), "cached on s0");
    // The move: `s1` holds the tenant now; the cache has not heard of it.
    h.place(t, 1, 2);
    let (tx, got) = recorded(async { services.uow.begin().await }).await;
    tx.unwrap().rollback().await.unwrap();
    assert_eq!(h.attempts(), [1, 1], "refused on s0, served by s1");
    assert_eq!(got.value(ROUTING_RETRIES, &[]), Some(1.0));
    let read = services.uow.begin_read(ReadConsistency::Eventual).await;
    read.unwrap().finish().await.unwrap();
    assert_eq!(h.attempts(), [1, 2], "later transactions go straight to s1");
    let next = h.router.services(t).await.unwrap();
    assert_eq!(next.shard(), &shard("s1"), "the stale entry was dropped");
}

#[tokio::test]
async fn the_ports_rebuilt_for_a_tenant_follow_the_retry_too() {
    let h = GatedShards::new();
    let t = tenant(1);
    h.place(t, 0, 1);
    let services = h.router.services(t).await.unwrap();
    let rebuilt = h.ports.uow.lock().unwrap().clone().expect("rebound");
    assert!(
        Arc::ptr_eq(&rebuilt, &services.uow),
        "over the tenant's uow"
    );
    h.place(t, 1, 2);
    rebuilt.begin().await.unwrap().rollback().await.unwrap();
    assert_eq!(h.attempts(), [1, 1]);
}

#[tokio::test]
async fn a_shard_that_refuses_twice_is_not_retried_again() {
    let h = GatedShards::new();
    let t = tenant(1);
    h.place(t, 0, 1);
    let services = h.router.services(t).await.unwrap();
    h.gates[0].release(t);
    let (err, got) = recorded(async { services.uow.begin().await.err() }).await;
    let err = err.expect("refused");
    assert_eq!(err.code(), ErrorCode::TenantNotHere);
    assert_eq!(err.code().client_facing(), ErrorCode::ShardUnavailable);
    assert_eq!(
        h.attempts(),
        [2, 0],
        "one retry, on the shard the catalog names"
    );
    assert_eq!(got.value(ROUTING_RETRIES, &[]), Some(1.0));
}

#[tokio::test]
async fn a_fenced_write_or_another_error_is_not_retried() {
    #[derive(Debug)]
    struct Moving;
    #[async_trait]
    impl UnitOfWork for Moving {
        async fn begin(&self) -> Result<Box<dyn Tx>, AppError> {
            Err(AppError::tenant_moving())
        }
    }
    #[derive(Debug)]
    struct AlwaysMoving;
    impl TenantBinding for AlwaysMoving {
        fn bind(&self, _: TenantId, _: PlacementEpoch) -> Arc<dyn UnitOfWork> {
            Arc::new(Moving)
        }
    }
    let world = FakeWorld::new();
    let directory = Arc::new(FakeTenantDirectory::new(world.ids.clone()));
    directory.add_shard(Shard::open(shard("s0")));
    directory.put_placement(placement(tenant(1), "s0", 1));
    let s0 = ShardServices::new(shard("s0"), world.services.clone(), Arc::new(AlwaysMoving));
    let router = TenantRouter::new([s0], directory);
    let services = router.services(tenant(1)).await.unwrap();
    let (err, got) = recorded(async { services.uow.begin().await.err() }).await;
    assert_eq!(err.unwrap().code(), ErrorCode::TenantMoving);
    assert_eq!(got.value(ROUTING_RETRIES, &[]), None);
}

/// Three connection failures in a row: the shard fails fast for five seconds, then the next
/// transaction probes it; a failed probe fails fast again, a good one closes the breaker.
#[tokio::test(start_paused = true)]
async fn a_shard_failing_three_times_fails_fast_then_is_probed_again() {
    let h = GatedShards::new();
    let (a, b) = (tenant(1), tenant(2));
    h.place(a, 1, 1);
    h.place(b, 0, 1);
    let services = h.router.services(a).await.unwrap();
    h.gates[1].set_down(true);
    for _ in 0..3 {
        let err = refused(&services).await;
        assert_eq!(err.code(), ErrorCode::ShardUnavailable);
        assert!(err.retry_after().is_some());
    }
    assert_eq!(h.attempts(), [0, 3]);
    let fast = refused(&services).await;
    assert_eq!(fast.code(), ErrorCode::ShardUnavailable);
    let routed = h.router.services(a).await.unwrap_err();
    assert_eq!(routed.code(), ErrorCode::ShardUnavailable);
    assert_eq!(h.attempts(), [0, 3], "failing fast, s1 is not tried");
    let other = h.router.services(b).await.unwrap();
    other.uow.begin().await.unwrap().rollback().await.unwrap();
    assert_eq!(h.attempts(), [1, 3], "s0's tenants are served");

    tokio::time::advance(OPEN_FOR).await;
    refused(&services).await;
    assert_eq!(h.attempts(), [1, 4], "probed after the window");
    refused(&services).await;
    assert_eq!(h.attempts(), [1, 4], "a failed probe fails fast again");

    tokio::time::advance(OPEN_FOR).await;
    h.gates[1].set_down(false);
    services
        .uow
        .begin()
        .await
        .unwrap()
        .rollback()
        .await
        .unwrap();
    h.gates[1].set_down(true);
    refused(&services).await;
    refused(&services).await;
    assert_eq!(h.attempts(), [1, 7], "a good probe reset the count");
}

#[tokio::test]
async fn the_placement_cache_counts_hits_misses_and_stale_answers() {
    let h = GatedShards::new();
    let t = tenant(1);
    h.place(t, 0, 1);
    let cache = DirectoryCache::with_ttl(h.directory.clone(), std::time::Duration::ZERO);
    let ((), got) = recorded(async {
        h.router.services(t).await.unwrap();
        h.router.services(t).await.unwrap();
        cache.placement(t).await.unwrap();
        h.directory.set_unavailable(true);
        cache.placement(t).await.unwrap().expect("stale");
        cache.placement(tenant(2)).await.unwrap_err();
    })
    .await;
    let value = |result| got.value(ROUTING_CACHE_REQUESTS, &[("result", result)]);
    assert_eq!(
        (value("hit"), value("miss"), value("stale")),
        (Some(1.0), Some(3.0), Some(1.0))
    );
}
