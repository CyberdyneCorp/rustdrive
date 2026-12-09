//! A node's tenant router over every shard it serves (phase 8, decisions T4, T6, T12, T23;
//! `docs/ops/sharding/runtime.md`).
//!
//! Each shard gets its own `ShardServices` (built over its own database, so its decision cache
//! and its unit of work follow that shard's event bus), with transactions guarded by the
//! shard's health: a shard that is down, behind the schema or failing fast answers 503
//! `shard_unavailable` at once, and only its tenants notice.
//!
//! - One shard: the router sends every tenant to it, without the catalog, as before.
//! - Several: the router reads placements from the catalog through the placement cache, which
//!   follows the catalog's `rustdrive_placements` notifications. An organization is resolved on
//!   the shard its placement names. Organizations without a placement get `shard_unavailable`
//!   until provisioning through the catalog lands (W2-PLACEMENT); an operator can pre-place
//!   them meanwhile.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::ports::BlobStore;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::tenant_directory::TenantDirectory;
use rustdrive_application::tenancy::{DirectoryCache, ShardServices, TenantRouter};
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::{AppError, ErrorCode};
use rustdrive_domain::TenantId;
use rustdrive_domain::shard::ShardId;
use rustdrive_postgres::catalog::PgTenantDirectory;
use rustdrive_postgres::shard_probe::ShardHealth;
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
        let services = super::shard_services(config, shard, blobs.clone())?;
        served.push((services, shard.health.clone()));
    }
    let Some(catalog) = shards.catalog() else {
        let (shard, _) = served.swap_remove(0);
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
    let by_shard = served
        .iter()
        .map(|(shard, health)| {
            let provisioner = Provisioner::new(shard.shard_wide(), master.clone());
            (shard.id().clone(), (provisioner, health.clone()))
        })
        .collect();
    let tenants = ShardedTenants {
        directory: Arc::new(cache.clone()),
        by_shard,
    };
    let services: Vec<ShardServices> = served.into_iter().map(|(s, _)| s).collect();
    Ok(NodeRouting {
        router: Arc::new(TenantRouter::new(services, Arc::new(cache))),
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

/// Resolves an organization on the shard its placement names.
#[derive(Debug)]
struct ShardedTenants {
    directory: Arc<dyn TenantDirectory>,
    by_shard: BTreeMap<ShardId, (Provisioner, Arc<ShardHealth>)>,
}

#[async_trait]
impl TenantResolver for ShardedTenants {
    async fn resolve(&self, caller: &Caller) -> Result<TenantId, AppError> {
        let placement = self
            .directory
            .by_org(&caller.org)
            .await?
            .ok_or_else(AppError::shard_unavailable)?;
        let (provisioner, health) = self
            .by_shard
            .get(&placement.shard)
            .ok_or_else(AppError::shard_unavailable)?;
        if !health.is_usable() {
            return Err(AppError::shard_unavailable());
        }
        provisioner.resolve(caller).await.map_err(|err| {
            if err.code() == ErrorCode::Unavailable {
                health.connection_failed();
                AppError::shard_unavailable()
            } else {
                err
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use rustdrive_application::fakes::FakeWorld;
    use rustdrive_application::fakes::tenant_directory::FakeTenantDirectory;
    use rustdrive_domain::shard::{Placement, PlacementEpoch, PlacementState};
    use rustdrive_domain::{OrgId, SubjectId};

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

    /// Two fake shards and a directory placing `org-b`'s tenant (provisioned on `s1`) there.
    async fn two_shards() -> (ShardedTenants, FakeWorld, Arc<ShardHealth>) {
        let (s0, s1) = (FakeWorld::new(), FakeWorld::new());
        let master = KmsKeyId("master".into());
        let on_s1 = Provisioner::new(&s1.services, master.clone());
        let tenant = on_s1.resolve(&caller("org-b")).await.unwrap();
        let directory = Arc::new(FakeTenantDirectory::new(Arc::new(UuidV7Ids)));
        directory.put_placement(Placement {
            tenant,
            org: OrgId::new("org-b"),
            short_id: "0123456789ab".into(),
            shard: shard("s1"),
            epoch: PlacementEpoch::FIRST,
            state: PlacementState::Active,
        });
        let health = ShardHealth::new(shard("s1"));
        let by_shard = BTreeMap::from([
            (
                shard("s0"),
                (
                    Provisioner::new(&s0.services, master.clone()),
                    ShardHealth::new(shard("s0")),
                ),
            ),
            (shard("s1"), (on_s1, health.clone())),
        ]);
        let tenants = ShardedTenants {
            directory,
            by_shard,
        };
        (tenants, s1, health)
    }

    #[tokio::test]
    async fn an_organization_resolves_on_the_shard_of_its_placement() {
        let (tenants, s1, _) = two_shards().await;
        let tenant = tenants.resolve(&caller("org-b")).await.unwrap();
        let state = s1.uow.state().await;
        assert!(state.tenants.tenants.contains_key(&tenant), "found on s1");
    }

    #[tokio::test]
    async fn an_organization_without_a_placement_is_not_created_anywhere() {
        let (tenants, _, _) = two_shards().await;
        let err = tenants.resolve(&caller("org-new")).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::ShardUnavailable);
    }

    #[tokio::test]
    async fn an_unusable_shard_answers_shard_unavailable() {
        let (tenants, _, health) = two_shards().await;
        health.record_check(false);
        let err = tenants.resolve(&caller("org-b")).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::ShardUnavailable);
        assert!(err.retry_after().is_some());
    }
}
