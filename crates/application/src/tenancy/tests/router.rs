//! The router contract (T4): one shard without a directory takes every tenant; with a
//! directory, each tenant reaches the shard its placement names, bound to its epoch, and a
//! tenant whose shard is unknown or not served gets `shard_unavailable`.

use std::sync::{Arc, Mutex, PoisonError};

use rustdrive_domain::shard::{
    Placement, PlacementEpoch, PlacementState, RoutingKeyKind, Shard, ShardId,
};
use rustdrive_domain::{OrgId, TenantId};
use uuid::Uuid;

use crate::ErrorCode;
use crate::fakes::FakeWorld;
use crate::fakes::tenant_directory::FakeTenantDirectory;
use crate::ports::tenant_directory::TenantDirectory;
use crate::tenancy::{ShardServices, TenantBinding, TenantRouter};
use crate::uow::UnitOfWork;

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

fn shard(id: &str) -> ShardId {
    ShardId::parse(id).unwrap()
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
