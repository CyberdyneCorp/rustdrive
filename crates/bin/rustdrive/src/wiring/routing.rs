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
//!   follows the catalog's `rustdrive_placements` notifications. An organization is resolved
//!   through the catalog (`Provisioner::through_catalog`, T8): a new one is placed by
//!   `tenancy.placement` and provisioned on its shard; a known one is admitted on the shard its
//!   placement names, through the tenant's own (gated) unit of work, so a shard that does not
//!   hold the placed tenant refuses it (`tenant_not_here`, then `shard_unavailable`) and
//!   nothing is created there.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::AppError;
use rustdrive_application::auth::TenantResolver;
use rustdrive_application::ports::BlobStore;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::tenant_directory::TenantDirectory;
use rustdrive_application::tenancy::{DirectoryCache, TenantRouter};
use rustdrive_application::usecases::tenancy::{PlacementCatalog, Provisioner};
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
        served.push(super::shard_services(
            config,
            shard,
            shards.catalog_db(),
            blobs.clone(),
        )?);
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
    let router = Arc::new(TenantRouter::cached(served, cache.clone()));
    let tenants = provisioner(router.clone(), Arc::new(cache), config, master);
    Ok(NodeRouting {
        router,
        tenants: Arc::new(tenants),
        catalog: Some(raw),
    })
}

/// Places new organizations through `directory` by `tenancy.placement` and provisions each on
/// `router`'s shard of its placement.
fn provisioner(
    router: Arc<TenantRouter>,
    directory: Arc<dyn TenantDirectory>,
    config: &Config,
    master: KmsKeyId,
) -> Provisioner {
    let catalog = PlacementCatalog {
        directory,
        policy: config.tenancy.placement_policy(),
    };
    Provisioner::through_catalog(router, catalog, master)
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use async_trait::async_trait;
    use rustdrive_application::ErrorCode;
    use rustdrive_application::auth::Caller;
    use rustdrive_application::fakes::FakeWorld;
    use rustdrive_application::fakes::tenant_directory::FakeTenantDirectory;
    use rustdrive_application::tenancy::{ShardServices, Unbound};
    use rustdrive_application::uow::{Tx, UnitOfWork};
    use rustdrive_domain::shard::{Placement, PlacementEpoch, PlacementState, Shard, ShardId};
    use rustdrive_domain::{OrgId, Role, SubjectId, TenantId};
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

    /// `world` as shard `id`, whose tenant transactions are guarded by `health`. Without
    /// `shard_wide`, only the tenant's own unit of work may be used.
    fn served(
        id: &str,
        world: &FakeWorld,
        health: &Arc<ShardHealth>,
        shard_wide: bool,
    ) -> ShardServices {
        let mut services = world.services.clone();
        if !shard_wide {
            services.uow = Arc::new(ShardWide);
        }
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
        tenants: Provisioner,
        directory: Arc<FakeTenantDirectory>,
        s0: FakeWorld,
        s1: FakeWorld,
        health: Arc<ShardHealth>,
    }

    /// Two fake shards and a catalog placing `org-b`'s tenant (provisioned on `s1`) there. With
    /// `shard_wide`, the shards' own units of work may be used (provisioning needs them).
    async fn two_shards(shard_wide: bool) -> TwoShards {
        let (s0, s1) = (FakeWorld::new(), FakeWorld::new());
        let master = KmsKeyId("master".into());
        let tenant = Provisioner::new(&s1.services, master.clone())
            .resolve(&caller("org-b"))
            .await
            .unwrap();
        let directory = Arc::new(FakeTenantDirectory::new(Arc::new(UuidV7Ids)));
        directory.add_shard(Shard::open(shard("s0")));
        directory.add_shard(Shard::open(shard("s1")));
        place(&directory, "org-b", tenant, "s1");
        let health = ShardHealth::new(shard("s1"));
        let shards = [
            served("s0", &s0, &ShardHealth::new(shard("s0")), shard_wide),
            served("s1", &s1, &health, shard_wide),
        ];
        let router = Arc::new(TenantRouter::new(shards, directory.clone()));
        let tenants = provisioner(router, directory.clone(), &Config::default(), master);
        TwoShards {
            tenants,
            directory,
            s0,
            s1,
            health,
        }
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
        let two = two_shards(false).await;
        let mut member = caller("org-b");
        member.roles.insert(Role::Member);
        let tenant = two.tenants.resolve(&member).await.unwrap();
        let state = two.s1.uow.state().await;
        assert!(state.tenants.tenants.contains_key(&tenant), "found on s1");
        drop(state);
        assert_eq!(tenants_of(&two.s1, "org-b").await, 1);
        assert_eq!(tenants_of(&two.s0, "org-b").await, 0);
    }

    /// A new organization is placed in the catalog and provisioned on that shard alone.
    #[tokio::test]
    async fn a_new_organization_is_placed_through_the_catalog_and_provisioned_on_its_shard() {
        let two = two_shards(true).await;
        let tenant = two.tenants.resolve(&caller("org-new")).await.unwrap();
        let placement = two
            .directory
            .by_org(&OrgId::new("org-new"))
            .await
            .unwrap()
            .expect("placed");
        assert_eq!(placement.tenant, tenant);
        assert_eq!(placement.state, PlacementState::Active);
        let (on, off) = match placement.shard.as_str() {
            "s0" => (&two.s0, &two.s1),
            _ => (&two.s1, &two.s0),
        };
        assert_eq!(tenants_of(on, "org-new").await, 1);
        assert_eq!(tenants_of(off, "org-new").await, 0);
        let again = two.tenants.resolve(&caller("org-new")).await.unwrap();
        assert_eq!(again, tenant, "resolved to the placement's tenant again");
    }

    #[tokio::test]
    async fn an_unusable_shard_answers_shard_unavailable() {
        let two = two_shards(false).await;
        two.health.record_check(false);
        let err = two.tenants.resolve(&caller("org-b")).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::ShardUnavailable);
        assert!(err.retry_after().is_some());
    }
}
