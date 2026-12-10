//! The contract every [`TenantDirectory`] adapter passes (tasks 1.1, 2.1, 2.3).
//!
//! One list of cases, expanded by
//! [`tenant_directory_contract_tests!`](crate::tenant_directory_contract_tests) into one test per
//! case, runs on [`FakeTenantDirectory`], on the [`DirectoryCache`](super::DirectoryCache) in
//! front of it (this crate's tests), and on `PgTenantDirectory`
//! (`crates/adapters/postgres/tests/catalog.rs`). Each case gets an empty catalog; the
//! [`Seed`] adds shards and placements the port cannot create, and [`ScriptedIds`] decides
//! which tenant IDs `provision` draws.

use std::collections::VecDeque;
use std::future::Future;
use std::panic::{AssertUnwindSafe, resume_unwind};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use futures::{FutureExt as _, StreamExt as _};
use rustdrive_domain::shard::{
    Placement, PlacementEpoch, PlacementPolicy, PlacementState, RoutingKeyKind, Shard, ShardId,
    short_id_for,
};
use rustdrive_domain::{OrgId, TenantId};
use uuid::Uuid;

use crate::ErrorCode;
use crate::fakes::tenant_directory::FakeTenantDirectory;
use crate::ports::IdGen;
use crate::ports::tenant_directory::{PlacementChange, Reservation, TenantDirectory};

/// Concurrent first requests of one organization in [`cases::ten_concurrent_provisions_create_one_placement`].
pub const PROVISIONERS: usize = 10;

/// Tenant IDs from a script, then fresh `UUIDv7`s.
#[derive(Debug, Default)]
pub struct ScriptedIds(Mutex<VecDeque<Uuid>>);

impl ScriptedIds {
    pub fn script(&self, ids: impl IntoIterator<Item = Uuid>) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(ids);
    }
}

impl IdGen for ScriptedIds {
    fn next(&self) -> Uuid {
        let scripted = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front();
        scripted.unwrap_or_else(Uuid::now_v7)
    }
}

/// What the port cannot do itself: register shards and store placements as they are.
#[async_trait]
pub trait Seed: Send + Sync + std::fmt::Debug {
    async fn add_shard(&self, shard: &Shard);
    async fn put_placement(&self, placement: &Placement);
    /// Runs after the case, also when it failed (dropping a test database).
    async fn finish(&self) {}
}

#[async_trait]
impl Seed for FakeTenantDirectory {
    async fn add_shard(&self, shard: &Shard) {
        FakeTenantDirectory::add_shard(self, shard.clone());
    }

    async fn put_placement(&self, placement: &Placement) {
        FakeTenantDirectory::put_placement(self, placement.clone());
    }
}

/// The directory under test, its ID source and its seed.
#[derive(Debug)]
pub struct Harness {
    pub directory: Arc<dyn TenantDirectory>,
    pub ids: Arc<ScriptedIds>,
    pub seed: Arc<dyn Seed>,
}

impl Harness {
    pub fn new(
        directory: Arc<dyn TenantDirectory>,
        ids: Arc<ScriptedIds>,
        seed: Arc<dyn Seed>,
    ) -> Self {
        Self {
            directory,
            ids,
            seed,
        }
    }

    /// The fake, wrapped by `wrap` (the identity, or a decorator under test).
    pub fn fake_with(
        wrap: impl FnOnce(Arc<dyn TenantDirectory>) -> Arc<dyn TenantDirectory>,
    ) -> Self {
        let ids = Arc::new(ScriptedIds::default());
        let fake = Arc::new(FakeTenantDirectory::new(ids.clone()));
        Self::new(wrap(fake.clone()), ids, fake)
    }
}

/// Runs one case, then the seed's `finish`, also when the case panicked.
pub async fn run(harness: &Harness, case: impl Future<Output = ()>) {
    let outcome = AssertUnwindSafe(case).catch_unwind().await;
    harness.seed.finish().await;
    if let Err(panic) = outcome {
        resume_unwind(panic);
    }
}

/// Expands into one `#[tokio::test]` per contract case. `$harness` is a future of
/// `Option<Harness>`; `None` skips (no database configured).
#[macro_export]
macro_rules! tenant_directory_contract_tests {
    ($harness:expr) => {
        $crate::tenant_directory_contract_tests!(@cases $harness;
            ten_concurrent_provisions_create_one_placement,
            a_duplicate_short_id_is_retried_never_stored_twice,
            provision_returns_an_existing_placement,
            activate_marks_a_provisioning_placement_active,
            activate_leaves_other_placements_alone,
            least_tenants_weighs_shards_and_skips_closed_ones,
            pre_placement_uses_the_named_shard,
            no_shard_for_a_new_tenant_is_unavailable,
            reserve_route_refuses_a_taken_site_slug,
            a_key_another_tenant_holds_is_a_conflict,
            a_held_key_is_a_conflict_also_for_an_unknown_tenant,
            a_key_for_an_unknown_tenant_is_invalid,
            reserve_route_is_idempotent_for_its_holder,
            a_malformed_routing_key_is_invalid,
            route_of_an_unknown_key_is_none,
            release_route_frees_only_the_holders_key,
            unknown_tenants_and_orgs_have_no_placement,
            shards_are_listed_by_id,
            a_placement_change_is_announced,
            an_org_id_of_any_length_is_placed);
    };
    (@cases $harness:expr; $($case:ident),+) => {
        $(
            #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
            async fn $case() {
                let Some(harness) = $harness.await else { return };
                $crate::tenancy::directory_contract::run(
                    &harness,
                    $crate::tenancy::directory_contract::cases::$case(&harness),
                )
                .await;
            }
        )+
    };
}

fn shard(id: &str) -> Shard {
    Shard::open(ShardId::parse(id).expect("a valid shard ID"))
}

fn org(name: &str) -> OrgId {
    OrgId::new(format!("org-{name}"))
}

async fn provision(harness: &Harness, name: &str) -> Placement {
    harness
        .directory
        .provision(&org(name), &PlacementPolicy::LeastTenants)
        .await
        .expect("provision")
}

fn code_of<T: std::fmt::Debug>(result: Result<T, crate::AppError>) -> ErrorCode {
    result.expect_err("an error").code()
}

/// The cases, in the order of [`tenant_directory_contract_tests!`](crate::tenant_directory_contract_tests).
pub mod cases {
    use super::*;

    pub async fn ten_concurrent_provisions_create_one_placement(h: &Harness) {
        h.seed.add_shard(&shard("s0")).await;
        h.seed.add_shard(&shard("s1")).await;
        let acme = org("acme");
        let calls = (0..PROVISIONERS).map(|_| {
            let directory = h.directory.clone();
            let acme = acme.clone();
            tokio::spawn(async move {
                directory
                    .provision(&acme, &PlacementPolicy::LeastTenants)
                    .await
            })
        });
        let placements: Vec<Placement> = futures::future::join_all(calls)
            .await
            .into_iter()
            .map(|joined| joined.expect("task").expect("provision"))
            .collect();
        let first = &placements[0];
        assert!(placements.iter().all(|p| p == first), "{placements:?}");
        assert_eq!(first.org, acme);
        assert_eq!(first.state, PlacementState::Provisioning);
        assert_eq!(first.epoch, PlacementEpoch::FIRST);
        assert_eq!(first.short_id, short_id_for(first.tenant));
        assert_eq!(
            h.directory
                .by_org(&acme)
                .await
                .expect("the directory answers")
                .as_ref(),
            Some(first)
        );
        assert_eq!(
            h.directory
                .placement(first.tenant)
                .await
                .expect("the directory answers")
                .as_ref(),
            Some(first)
        );
        // Only one placement exists: the next organization goes to the emptier shard.
        let next = provision(h, "next").await;
        assert_ne!(next.shard, first.shard);
    }

    pub async fn a_duplicate_short_id_is_retried_never_stored_twice(h: &Harness) {
        h.seed.add_shard(&shard("s0")).await;
        let tail = 0x0000_0000_0000_0000_0000_c011_1de0_0001_u128;
        let held = Uuid::from_u128(0x1111_0000_0000_7000_8000_0000_0000_0000 | tail);
        let colliding = Uuid::from_u128(0x2222_0000_0000_7000_8000_0000_0000_0000 | tail);
        let fresh = Uuid::from_u128(0x3333_0000_0000_7000_8000_0000_0000_00f0);
        let existing = Placement {
            tenant: TenantId::from_uuid(held),
            org: org("first"),
            short_id: short_id_for(TenantId::from_uuid(held)),
            shard: shard("s0").id,
            epoch: PlacementEpoch::FIRST,
            state: PlacementState::Active,
        };
        h.seed.put_placement(&existing).await;
        assert_eq!(
            short_id_for(TenantId::from_uuid(colliding)),
            existing.short_id
        );
        h.ids.script([colliding, fresh]);
        let placement = provision(h, "second").await;
        assert_eq!(placement.tenant, TenantId::from_uuid(fresh));
        assert_eq!(placement.short_id, short_id_for(placement.tenant));
        assert_ne!(placement.short_id, existing.short_id);
        assert_eq!(
            h.directory
                .placement(existing.tenant)
                .await
                .expect("the directory answers"),
            Some(existing)
        );
    }

    pub async fn provision_returns_an_existing_placement(h: &Harness) {
        h.seed.add_shard(&shard("s0")).await;
        let first = provision(h, "acme").await;
        h.seed.add_shard(&shard("s1")).await;
        let again = provision(h, "acme").await;
        assert_eq!(again, first);
    }

    async fn placement_of(h: &Harness, tenant: TenantId) -> Placement {
        h.directory
            .placement(tenant)
            .await
            .expect("the directory answers")
            .expect("a placement")
    }

    pub async fn activate_marks_a_provisioning_placement_active(h: &Harness) {
        h.seed.add_shard(&shard("s0")).await;
        let placed = provision(h, "acme").await;
        h.directory.activate(placed.tenant).await.expect("activate");
        let active = Placement {
            state: PlacementState::Active,
            ..placed.clone()
        };
        assert_eq!(placement_of(h, placed.tenant).await, active);
        h.directory.activate(placed.tenant).await.expect("again");
        assert_eq!(placement_of(h, placed.tenant).await, active);
    }

    /// A moving placement stays moving; an unknown tenant changes nothing.
    pub async fn activate_leaves_other_placements_alone(h: &Harness) {
        h.seed.add_shard(&shard("s0")).await;
        let moving = Placement {
            state: PlacementState::Moving,
            ..provision(h, "acme").await
        };
        h.seed.put_placement(&moving).await;
        h.directory.activate(moving.tenant).await.expect("activate");
        assert_eq!(placement_of(h, moving.tenant).await, moving);
        let unknown = TenantId::from_uuid(Uuid::now_v7());
        h.directory.activate(unknown).await.expect("activate");
        let found = h.directory.placement(unknown).await;
        assert_eq!(found.expect("the directory answers"), None);
    }

    pub async fn least_tenants_weighs_shards_and_skips_closed_ones(h: &Harness) {
        h.seed.add_shard(&shard("s0")).await;
        h.seed
            .add_shard(&Shard {
                weight: 2,
                ..shard("s1")
            })
            .await;
        h.seed
            .add_shard(&Shard {
                accepts_tenants: false,
                ..shard("s2")
            })
            .await;
        let mut picked = Vec::new();
        for name in ["a", "b", "c", "d"] {
            picked.push(provision(h, name).await.shard.to_string());
        }
        // 0/1 vs 0/2: tie, s0. 1/1 vs 0/2: s1. 1/1 vs 1/2: s1. 1/1 vs 2/2: tie, s0.
        assert_eq!(picked, ["s0", "s1", "s1", "s0"]);
    }

    pub async fn pre_placement_uses_the_named_shard(h: &Harness) {
        h.seed.add_shard(&shard("s0")).await;
        h.seed
            .add_shard(&Shard {
                accepts_tenants: false,
                ..shard("s1")
            })
            .await;
        let policy = PlacementPolicy::Shard(shard("s1").id);
        let placement = h
            .directory
            .provision(&org("acme"), &policy)
            .await
            .expect("the directory answers");
        assert_eq!(placement.shard, shard("s1").id);
        let unknown = PlacementPolicy::Shard(shard("s9").id);
        let code = code_of(h.directory.provision(&org("other"), &unknown).await);
        assert_eq!(code, ErrorCode::Unavailable);
    }

    pub async fn no_shard_for_a_new_tenant_is_unavailable(h: &Harness) {
        let code = code_of(provision_result(h, "acme").await);
        assert_eq!(code, ErrorCode::Unavailable);
        h.seed
            .add_shard(&Shard {
                accepts_tenants: false,
                ..shard("s0")
            })
            .await;
        let code = code_of(provision_result(h, "acme").await);
        assert_eq!(code, ErrorCode::Unavailable);
        assert_eq!(
            h.directory
                .by_org(&org("acme"))
                .await
                .expect("the directory answers"),
            None
        );
    }

    async fn provision_result(h: &Harness, name: &str) -> Result<Placement, crate::AppError> {
        h.directory
            .provision(&org(name), &PlacementPolicy::LeastTenants)
            .await
    }

    async fn reserve(
        h: &Harness,
        kind: RoutingKeyKind,
        key: &str,
        tenant: TenantId,
    ) -> Result<(), crate::AppError> {
        h.directory.reserve_route(kind, key, tenant).await.map(drop)
    }

    async fn route_of(h: &Harness, kind: RoutingKeyKind, key: &str) -> Option<TenantId> {
        h.directory
            .route(kind, key)
            .await
            .expect("the directory answers")
    }

    /// Tenants on two shards: the catalog, not each shard, decides who holds a slug.
    pub async fn reserve_route_refuses_a_taken_site_slug(h: &Harness) {
        h.seed.add_shard(&shard("s0")).await;
        h.seed.add_shard(&shard("s1")).await;
        let (a, b) = (provision(h, "a").await, provision(h, "b").await);
        assert_ne!(a.shard, b.shard);
        let slug = RoutingKeyKind::SiteSlug;
        reserve(h, slug, "docs", a.tenant).await.expect("reserved");
        let taken = reserve(h, slug, "docs", b.tenant).await;
        assert_eq!(code_of(taken), ErrorCode::SlugTaken);
        assert_eq!(route_of(h, slug, "docs").await, Some(a.tenant));
    }

    pub async fn a_key_another_tenant_holds_is_a_conflict(h: &Harness) {
        h.seed.add_shard(&shard("s0")).await;
        let (a, b) = (provision(h, "a").await, provision(h, "b").await);
        let access_key = RoutingKeyKind::AccessKey;
        reserve(h, access_key, "RDAK1", a.tenant)
            .await
            .expect("reserved");
        let taken = reserve(h, access_key, "RDAK1", b.tenant).await;
        assert_eq!(code_of(taken), ErrorCode::Conflict);
        // The same key under another kind is another route.
        reserve(h, RoutingKeyKind::SiteSlug, "RDAK1", b.tenant)
            .await
            .expect("reserved");
        assert_eq!(route_of(h, access_key, "RDAK1").await, Some(a.tenant));
        assert_eq!(
            route_of(h, RoutingKeyKind::SiteSlug, "RDAK1").await,
            Some(b.tenant)
        );
    }

    /// A key someone holds answers with its holder first, whoever asks.
    pub async fn a_held_key_is_a_conflict_also_for_an_unknown_tenant(h: &Harness) {
        h.seed.add_shard(&shard("s0")).await;
        let a = provision(h, "a").await;
        let slug = RoutingKeyKind::SiteSlug;
        reserve(h, slug, "docs", a.tenant).await.expect("reserved");
        let unknown = TenantId::from_uuid(Uuid::now_v7());
        let taken = reserve(h, slug, "docs", unknown).await;
        assert_eq!(code_of(taken), ErrorCode::SlugTaken);
        assert_eq!(route_of(h, slug, "docs").await, Some(a.tenant));
    }

    pub async fn a_key_for_an_unknown_tenant_is_invalid(h: &Harness) {
        h.seed.add_shard(&shard("s0")).await;
        let unknown = TenantId::from_uuid(Uuid::now_v7());
        let slug = RoutingKeyKind::SiteSlug;
        let refused = reserve(h, slug, "docs", unknown).await;
        assert_eq!(code_of(refused), ErrorCode::InvalidRequest);
        assert_eq!(route_of(h, slug, "docs").await, None);
    }

    pub async fn reserve_route_is_idempotent_for_its_holder(h: &Harness) {
        h.seed.add_shard(&shard("s0")).await;
        let a = provision(h, "a").await;
        let hash = "0f".repeat(32);
        for expected in [Reservation::Fresh, Reservation::AlreadyHeld] {
            let reserved = h
                .directory
                .reserve_route(RoutingKeyKind::ShareLink, &hash, a.tenant)
                .await
                .expect("the directory answers");
            assert_eq!(reserved, expected);
        }
        let route = h.directory.route(RoutingKeyKind::ShareLink, &hash).await;
        assert_eq!(route.expect("the directory answers"), Some(a.tenant));
    }

    pub async fn a_malformed_routing_key_is_invalid(h: &Harness) {
        h.seed.add_shard(&shard("s0")).await;
        let a = provision(h, "a").await;
        for (kind, key) in [
            (RoutingKeyKind::ShareLink, "not-a-hash".to_owned()),
            (RoutingKeyKind::FileRequest, "AB".repeat(32)),
            (RoutingKeyKind::SiteSlug, String::new()),
            (RoutingKeyKind::AccessKey, "k".repeat(257)),
        ] {
            let result = h.directory.reserve_route(kind, &key, a.tenant).await;
            assert_eq!(code_of(result), ErrorCode::InvalidRequest, "{kind} {key:?}");
        }
    }

    pub async fn route_of_an_unknown_key_is_none(h: &Harness) {
        let hash = "ab".repeat(32);
        for kind in RoutingKeyKind::ALL {
            assert_eq!(
                h.directory
                    .route(*kind, &hash)
                    .await
                    .expect("the directory answers"),
                None
            );
        }
    }

    pub async fn release_route_frees_only_the_holders_key(h: &Harness) {
        h.seed.add_shard(&shard("s0")).await;
        let (a, b) = (provision(h, "a").await, provision(h, "b").await);
        let hash = "1e".repeat(32);
        let kind = RoutingKeyKind::FileRequest;
        h.directory
            .reserve_route(kind, &hash, a.tenant)
            .await
            .expect("the directory answers");
        h.directory
            .release_route(kind, &hash, b.tenant)
            .await
            .expect("the directory answers");
        assert_eq!(
            h.directory
                .route(kind, &hash)
                .await
                .expect("the directory answers"),
            Some(a.tenant)
        );
        h.directory
            .release_route(kind, &hash, a.tenant)
            .await
            .expect("the directory answers");
        assert_eq!(
            h.directory
                .route(kind, &hash)
                .await
                .expect("the directory answers"),
            None
        );
        h.directory
            .reserve_route(kind, &hash, b.tenant)
            .await
            .expect("the directory answers");
        assert_eq!(
            h.directory
                .route(kind, &hash)
                .await
                .expect("the directory answers"),
            Some(b.tenant)
        );
        // Releasing a key nobody holds is not an error.
        h.directory
            .release_route(RoutingKeyKind::SiteSlug, "nobody", a.tenant)
            .await
            .expect("the directory answers");
    }

    pub async fn unknown_tenants_and_orgs_have_no_placement(h: &Harness) {
        let tenant = TenantId::from_uuid(Uuid::now_v7());
        assert_eq!(
            h.directory
                .placement(tenant)
                .await
                .expect("the directory answers"),
            None
        );
        assert_eq!(
            h.directory
                .by_org(&org("nobody"))
                .await
                .expect("the directory answers"),
            None
        );
    }

    pub async fn shards_are_listed_by_id(h: &Harness) {
        let draining = Shard {
            state: rustdrive_domain::shard::ShardState::Draining,
            weight: 3,
            ..shard("s1")
        };
        h.seed.add_shard(&draining).await;
        h.seed.add_shard(&shard("s0")).await;
        let listed = h.directory.shards().await.expect("the directory answers");
        assert_eq!(listed, [shard("s0"), draining]);
    }

    pub async fn a_placement_change_is_announced(h: &Harness) {
        h.seed.add_shard(&shard("s0")).await;
        h.seed.add_shard(&shard("s1")).await;
        let mut changes = h
            .directory
            .subscribe()
            .await
            .expect("the directory answers");
        let placement = provision(h, "acme").await;
        let moved = Placement {
            shard: shard("s1").id,
            epoch: placement.epoch.next(),
            state: PlacementState::Active,
            ..placement.clone()
        };
        h.seed.put_placement(&moved).await;
        for _ in 0..2 {
            let change = tokio::time::timeout(Duration::from_secs(2), changes.next())
                .await
                .expect("a notification within 2 s");
            assert_eq!(change, Some(PlacementChange::Tenant(placement.tenant)));
        }
        assert_eq!(
            h.directory
                .placement(placement.tenant)
                .await
                .expect("the directory answers"),
            Some(moved)
        );
    }

    /// The identity provider decides an organization's length; the catalog takes it as the
    /// shard's `tenants.org_id` does.
    pub async fn an_org_id_of_any_length_is_placed(h: &Harness) {
        h.seed.add_shard(&shard("s0")).await;
        let long = OrgId::new("o".repeat(1000));
        let placed = h
            .directory
            .provision(&long, &PlacementPolicy::LeastTenants)
            .await
            .expect("provision");
        assert_eq!(placed.org, long);
        let found = h.directory.by_org(&long).await;
        assert_eq!(found.expect("the directory answers"), Some(placed));
    }
}

#[cfg(test)]
mod tests {
    use super::Harness;

    crate::tenant_directory_contract_tests!(async { Some(Harness::fake_with(|fake| fake)) });
}
