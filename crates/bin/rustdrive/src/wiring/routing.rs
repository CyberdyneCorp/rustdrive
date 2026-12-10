//! A node's tenant router over every shard it serves (phase 8, decisions T4, T6, T12, T23;
//! `docs/ops/sharding/runtime.md`).
//!
//! Each shard gets its own `ShardServices` (built over its own database, so its decision cache
//! and its unit of work follow that shard's event bus), with transactions guarded by the
//! shard's health: a shard whose last readiness check found it down or behind the schema
//! answers 503 `shard_unavailable` at once, and only its tenants notice.
//!
//! - One shard: the router sends every tenant to it, without the catalog, as before.
//! - Several: the router reads placements from the catalog through the placement cache, which
//!   follows the catalog's `rustdrive_placements` notifications. An organization is resolved on
//!   the shard its placement names, through the tenant's own (gated) unit of work, and only to
//!   the placement's tenant: nothing is provisioned. An organization without a placement, or
//!   whose placed tenant the shard does not hold, gets `shard_unavailable` until provisioning
//!   through the catalog lands (W2-PLACEMENT).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::ports::BlobStore;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::tenant_directory::TenantDirectory;
use rustdrive_application::tenancy::{DirectoryCache, ShardServices, TenantRouter};
use rustdrive_application::uow::UnitOfWork;
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_domain::shard::{Placement, ShardId};
use rustdrive_domain::{OrgId, TenantId};
use rustdrive_postgres::catalog::PgTenantDirectory;
use tokio::task::JoinHandle;

use super::postgres::NodeShards;
use crate::config::Config;

/// How long a failed or ended subscription waits before it is started again.
const RESUBSCRIBE: Duration = Duration::from_secs(5);

/// What the request roles of a node route with.
#[derive(Debug, Clone)]
pub struct NodeRouting {
    pub router: Arc<TenantRouter>,
    /// Resolves an organization to its tenant, on the tenant's shard.
    pub tenants: Arc<dyn TenantResolver>,
    /// The catalog without the cache, on a node with more than one shard: the change stream's
    /// placement listener re-reads moved tenants there.
    pub catalog: Option<Arc<dyn TenantDirectory>>,
}

/// The router over every shard of `shards`. Needs a Tokio runtime (the cache's listener and the
/// shards' decision-cache invalidators).
pub fn routing(
    config: &Config,
    shards: &NodeShards,
    blobs: &Arc<dyn BlobStore>,
) -> anyhow::Result<NodeRouting> {
    let master = KmsKeyId(config.kms.key_id.clone());
    let mut served = Vec::new();
    for shard in shards.shards() {
        served.push(super::shard_services(config, shard, blobs.clone())?);
    }
    let Some(catalog) = shards.catalog() else {
        let shard = served.swap_remove(0);
        let tenants = Provisioner::new(shard.shard_wide(), master);
        return Ok(NodeRouting {
            router: Arc::new(TenantRouter::with_shard(shard)),
            tenants: Arc::new(tenants),
            catalog: None,
        });
    };
    let raw: Arc<dyn TenantDirectory> =
        Arc::new(PgTenantDirectory::new(catalog, Arc::new(UuidV7Ids)));
    let cache = DirectoryCache::new(raw.clone());
    let follower = cache.clone();
    keep_following("routing cache", move || {
        let cache = follower.clone();
        async move { cache.follow().await }
    });
    let tenants = ShardedTenants::new(Arc::new(cache.clone()), &served, &master);
    Ok(NodeRouting {
        router: Arc::new(TenantRouter::new(served, Arc::new(cache))),
        tenants: Arc::new(tenants),
        catalog: Some(raw),
    })
}

/// Runs `follow` (which starts a subscription and returns its task) again whenever it fails to
/// start or its task ends, after [`RESUBSCRIBE`]: a catalog that is down at startup is followed
/// once it is back.
pub fn keep_following<F, Fut>(what: &'static str, follow: F) -> JoinHandle<()>
where
    F: Fn() -> Fut + Send + 'static,
    Fut: Future<Output = Result<JoinHandle<()>, AppError>> + Send,
{
    tokio::spawn(async move {
        loop {
            match follow().await {
                Ok(task) => {
                    let _ = task.await;
                }
                Err(err) => warn_unfollowed(what, &err),
            }
            tokio::time::sleep(RESUBSCRIBE).await;
        }
    })
}

#[allow(
    clippy::cognitive_complexity,
    reason = "clippy counts expanded tracing macros; SonarSource cognitive complexity is 0"
)]
fn warn_unfollowed(what: &str, err: &AppError) {
    tracing::warn!(what, error = ?err, "cannot follow catalog placement changes yet; retrying");
}

/// Resolves an organization on the shard its placement names, to the placement's tenant.
#[derive(Debug)]
struct ShardedTenants {
    directory: Arc<dyn TenantDirectory>,
    by_shard: BTreeMap<ShardId, (ShardServices, Provisioner)>,
}

impl ShardedTenants {
    fn new(
        directory: Arc<dyn TenantDirectory>,
        shards: &[ShardServices],
        master: &KmsKeyId,
    ) -> Self {
        let by_shard = shards
            .iter()
            .map(|shard| {
                let provisioner = Provisioner::new(shard.shard_wide(), master.clone());
                (shard.id().clone(), (shard.clone(), provisioner))
            })
            .collect();
        Self {
            directory,
            by_shard,
        }
    }
}

#[async_trait]
impl TenantResolver for ShardedTenants {
    /// Every transaction runs on the tenant's own unit of work (the shard's health and
    /// residency gates). The shard must hold the placement's tenant for the organization;
    /// otherwise the answer is `shard_unavailable` and nothing is created.
    async fn resolve(&self, caller: &Caller) -> Result<TenantId, AppError> {
        let placement = self
            .directory
            .by_org(&caller.org)
            .await?
            .ok_or_else(AppError::shard_unavailable)?;
        let (shard, provisioner) = self
            .by_shard
            .get(&placement.shard)
            .ok_or_else(AppError::shard_unavailable)?;
        let bound = shard.for_tenant(placement.tenant, placement.epoch);
        let held = held_tenant(bound.uow.as_ref(), &caller.org).await?;
        if held != Some(placement.tenant) {
            warn_not_held(&placement, held);
            return Err(AppError::shard_unavailable());
        }
        let provisioner = provisioner.bound_to(bound.uow.clone());
        provisioner.admit(caller, placement.tenant).await?;
        Ok(placement.tenant)
    }
}

/// The tenant the shard holds for `org`.
async fn held_tenant(uow: &dyn UnitOfWork, org: &OrgId) -> Result<Option<TenantId>, AppError> {
    let mut tx = uow.begin().await?;
    Ok(tx.tenants().find_by_org(org).await?.map(|t| t.id))
}

#[allow(
    clippy::cognitive_complexity,
    reason = "clippy counts expanded tracing macros; SonarSource cognitive complexity is 0"
)]
fn warn_not_held(placement: &Placement, held: Option<TenantId>) {
    tracing::warn!(
        org = %placement.org,
        placed = %placement.tenant,
        shard = %placement.shard,
        held = ?held,
        "the placed tenant is not on its shard; refusing the organization until it is provisioned"
    );
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use rustdrive_application::ErrorCode;
    use rustdrive_application::fakes::FakeWorld;
    use rustdrive_application::fakes::tenant_directory::FakeTenantDirectory;
    use rustdrive_application::tenancy::Unbound;
    use rustdrive_application::uow::Tx;
    use rustdrive_domain::shard::{PlacementEpoch, PlacementState};
    use rustdrive_domain::{Role, SubjectId};
    use rustdrive_postgres::shard_probe::{GuardedBinding, ShardHealth};

    use super::*;

    fn caller(org: &str) -> Caller {
        Caller {
            org: OrgId::new(org),
            subject: SubjectId::new("alice"),
            roles: BTreeSet::new(),
        }
    }

    fn shard(id: &str) -> ShardId {
        ShardId::parse(id).unwrap()
    }

    /// A shard-wide unit of work that must not be used: requests go through the tenant's own.
    #[derive(Debug)]
    struct ShardWide;

    #[async_trait]
    impl UnitOfWork for ShardWide {
        async fn begin(&self) -> Result<Box<dyn Tx>, AppError> {
            Err(AppError::internal("the shard-wide unit of work was used"))
        }
    }

    /// `world` as shard `id`, whose tenant transactions are guarded by `health`.
    fn served(id: &str, world: &FakeWorld, health: &Arc<ShardHealth>) -> ShardServices {
        let mut services = world.services.clone();
        services.uow = Arc::new(ShardWide);
        let binding = GuardedBinding::new(Arc::new(Unbound(world.uow.clone())), health.clone());
        ShardServices::new(shard(id), services, Arc::new(binding))
    }

    fn place(directory: &FakeTenantDirectory, org: &str, tenant: TenantId, on: &str) {
        directory.put_placement(Placement {
            tenant,
            org: OrgId::new(org),
            short_id: "0123456789ab".into(),
            shard: shard(on),
            epoch: PlacementEpoch::FIRST,
            state: PlacementState::Active,
        });
    }

    struct TwoShards {
        tenants: ShardedTenants,
        directory: Arc<FakeTenantDirectory>,
        s0: FakeWorld,
        s1: FakeWorld,
        health: Arc<ShardHealth>,
    }

    /// Two fake shards and a directory placing `org-b`'s tenant (provisioned on `s1`) there.
    async fn two_shards() -> TwoShards {
        let (s0, s1) = (FakeWorld::new(), FakeWorld::new());
        let master = KmsKeyId("master".into());
        let tenant = Provisioner::new(&s1.services, master.clone())
            .resolve(&caller("org-b"))
            .await
            .unwrap();
        let directory = Arc::new(FakeTenantDirectory::new(Arc::new(UuidV7Ids)));
        place(&directory, "org-b", tenant, "s1");
        let health = ShardHealth::new(shard("s1"));
        let shards = [
            served("s0", &s0, &ShardHealth::new(shard("s0"))),
            served("s1", &s1, &health),
        ];
        let tenants = ShardedTenants::new(directory.clone(), &shards, &master);
        TwoShards {
            tenants,
            directory,
            s0,
            s1,
            health,
        }
    }

    fn new_tenant() -> TenantId {
        TenantId::from_uuid(uuid::Uuid::now_v7())
    }

    /// The tenants `world` holds for `org`.
    async fn tenants_of(world: &FakeWorld, org: &str) -> usize {
        let state = world.uow.state().await;
        let org = OrgId::new(org);
        state
            .tenants
            .tenants
            .values()
            .filter(|t| t.org == org)
            .count()
    }

    /// Resolved, and the member's personal drive made, through the tenant's own unit of work
    /// only (the shard-wide one fails).
    #[tokio::test]
    async fn an_organization_resolves_on_the_shard_of_its_placement() {
        let two = two_shards().await;
        let mut member = caller("org-b");
        member.roles.insert(Role::Member);
        let tenant = two.tenants.resolve(&member).await.unwrap();
        let state = two.s1.uow.state().await;
        assert!(state.tenants.tenants.contains_key(&tenant), "found on s1");
        drop(state);
        assert_eq!(tenants_of(&two.s1, "org-b").await, 1);
    }

    #[tokio::test]
    async fn an_organization_without_a_placement_is_not_created_anywhere() {
        let two = two_shards().await;
        let err = two.tenants.resolve(&caller("org-new")).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::ShardUnavailable);
        assert_eq!(tenants_of(&two.s0, "org-new").await, 0);
        assert_eq!(tenants_of(&two.s1, "org-new").await, 0);
    }

    /// A placement whose tenant the shard does not hold (placed before it was provisioned):
    /// refused, and no tenant with another ID is created for the organization.
    #[tokio::test]
    async fn a_placed_tenant_missing_on_its_shard_is_refused_and_not_created() {
        let two = two_shards().await;
        place(&two.directory, "org-c", new_tenant(), "s0");
        let err = two.tenants.resolve(&caller("org-c")).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::ShardUnavailable);
        assert_eq!(tenants_of(&two.s0, "org-c").await, 0);
    }

    /// The shard's tenant of the organization is not the placement's: refused.
    #[tokio::test]
    async fn a_shard_holding_another_tenant_for_the_organization_is_refused() {
        let two = two_shards().await;
        let state = two.s0.uow.state().await;
        let held = state.tenants.tenants.values().next().unwrap().org.clone();
        drop(state);
        place(&two.directory, held.as_str(), new_tenant(), "s0");
        let err = two
            .tenants
            .resolve(&caller(held.as_str()))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::ShardUnavailable);
    }

    #[tokio::test]
    async fn an_unusable_shard_answers_shard_unavailable() {
        let two = two_shards().await;
        two.health.record_check(false);
        let err = two.tenants.resolve(&caller("org-b")).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::ShardUnavailable);
        assert!(err.retry_after().is_some());
    }
}
