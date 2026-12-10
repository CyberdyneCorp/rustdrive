//! Authorization (`authz.backend`, decision B1).
//!
//! - `postgres`: the interim drive-membership rule (design D5) over Postgres; see
//!   `docs/authz.md`. Removed at the phase-2 exit gate.
//! - `pyloros`: [`RebacAuthz`] over the Pyloros `ReBAC` graph, behind the decision cache. The
//!   membership tables only name the candidate drives of a drive listing; the graph decides.
//!
//! Checks reaching either backend are timed in `rustdrive_authz_check_duration_seconds`
//! (`TimedAuthz`, `TimedRebac` under the cache, so only misses count).

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::UnitOfWork;
use rustdrive_application::authz::{
    CacheInvalidator, CachedRebac, RebacAuthz, TimedAuthz, TimedRebac,
};
use rustdrive_application::ports::{AuthzPort, RebacPort};
use rustdrive_auth_pyloros::{PylorosRebac, PylorosRebacConfig};
use rustdrive_postgres::{Database, PgAuthz};

use crate::config::{AuthzBackend, Config, PylorosAuthzConfig};

/// The graph the API node checks and writes through: the Pyloros adapter behind the decision
/// cache, or `None` with `authz.backend = "postgres"`. Build it once per process and share it
/// between [`authz`] and the request path's relationship writes, so a write clears the cache
/// the checks read. Needs a Tokio runtime (the cache's invalidator).
pub fn graph(config: &Config, db: &Database) -> anyhow::Result<Option<Arc<dyn RebacPort>>> {
    let Some(rebac) = rebac(config)? else {
        return Ok(None);
    };
    Ok(Some(decision_cache(
        config,
        db,
        Arc::new(TimedRebac(rebac)),
    )))
}

/// The Pyloros adapter without a cache, for the worker's relay; `None` with
/// `authz.backend = "postgres"`.
pub fn rebac(config: &Config) -> anyhow::Result<Option<Arc<dyn RebacPort>>> {
    match config.authz.backend {
        AuthzBackend::Postgres => Ok(None),
        AuthzBackend::Pyloros => pyloros_rebac(&config.authz.pyloros).map(Some),
    }
}

/// The `AuthzPort`: [`RebacAuthz`] over `graph` when there is one, else the interim rule.
pub fn authz(
    db: &Database,
    uow: Arc<dyn UnitOfWork>,
    graph: Option<Arc<dyn RebacPort>>,
) -> Arc<dyn AuthzPort> {
    select(Arc::new(PgAuthz::new(db)), uow, graph)
}

/// [`authz`] for one tenant: the membership rows are read through the tenant's unit of work
/// too, so every decision passes the tenant gate on the tenant's shard (phase 8, T5).
pub fn tenant_authz(
    uow: Arc<dyn UnitOfWork>,
    graph: Option<Arc<dyn RebacPort>>,
) -> Arc<dyn AuthzPort> {
    select(Arc::new(PgAuthz::over(uow.clone())), uow, graph)
}

fn select(
    memberships: Arc<dyn AuthzPort>,
    uow: Arc<dyn UnitOfWork>,
    graph: Option<Arc<dyn RebacPort>>,
) -> Arc<dyn AuthzPort> {
    match graph {
        None => Arc::new(TimedAuthz(memberships)),
        Some(graph) => Arc::new(RebacAuthz::new(graph, uow, memberships)),
    }
}

/// The `RebacPort` over Pyloros. `Config::validate` already refused a Pyloros backend without
/// `authz.pyloros.{url,client_id,client_secret}`.
fn pyloros_rebac(config: &PylorosAuthzConfig) -> anyhow::Result<Arc<dyn RebacPort>> {
    let (Some(url), Some(client_id), Some(secret)) = (
        config.url.as_deref(),
        config.client_id.as_deref(),
        config.client_secret.clone(),
    ) else {
        anyhow::bail!("authz.pyloros.url, client_id and client_secret are required");
    };
    let mut adapter = PylorosRebacConfig::new(url, client_id, secret);
    adapter.request_timeout = Duration::from_millis(config.request_timeout_ms);
    adapter.write_timeout = Duration::from_millis(config.write_timeout_ms);
    Ok(Arc::new(PylorosRebac::new(adapter)?))
}

/// How long the outbox's request-path lease outlives `authz.pyloros.write_timeout_ms` (design
/// D-2.4): the commit and the claim transaction come before the delivery starts. Keep it equal
/// to the outbox's margin.
pub const DELIVERY_MARGIN: Duration = Duration::from_secs(1);

/// The decision cache (decision B7) in front of `graph`. A background task follows the event
/// bus and clears a tenant when another node changes its graph, with a quiet period covering
/// the request path's whole delivery (`write_timeout_ms` plus [`DELIVERY_MARGIN`]).
/// `authz.cache_ttl_seconds = 0` disables the cache. Needs a Tokio runtime.
fn decision_cache(config: &Config, db: &Database, graph: Arc<dyn RebacPort>) -> Arc<dyn RebacPort> {
    let ttl = config.authz.cache_ttl_seconds;
    if ttl == 0 {
        return graph;
    }
    let cache = CachedRebac::new(graph, Duration::from_secs(ttl));
    let quiet = quiet_period(config);
    let invalidator =
        CacheInvalidator::new(cache.clone(), super::postgres::unit_of_work(db), quiet);
    let bus = super::event_bus::event_bus(db);
    tokio::spawn(invalidator.run(bus, |err| {
        tracing::warn!(error = %err, "decision cache invalidation failed; cache cleared");
    }));
    Arc::new(cache)
}

/// How long a tenant cleared from the bus stores no decision.
fn quiet_period(config: &Config) -> Duration {
    Duration::from_millis(config.authz.pyloros.write_timeout_ms) + DELIVERY_MARGIN
}

#[cfg(test)]
mod tests {
    use rustdrive_application::fakes::{FakeRebac, FakeWorld, TestAuthz};
    use rustdrive_domain::Access;
    use rustdrive_postgres::DbSettings;
    use secrecy::SecretString;

    use super::*;

    #[test]
    fn the_pyloros_adapter_needs_its_client() {
        let mut config = PylorosAuthzConfig::default();
        assert!(pyloros_rebac(&config).is_err());
        config.url = Some("http://pyloros:8080".into());
        config.client_id = Some("rustdrive-service".into());
        config.client_secret = Some(SecretString::from("s"));
        assert!(pyloros_rebac(&config).is_ok());
    }

    #[test]
    fn the_postgres_backend_builds_no_graph() {
        assert!(rebac(&Config::default()).unwrap().is_none());
    }

    /// `postgres` answers from the membership rows, `pyloros` asks the graph.
    #[tokio::test]
    async fn the_graph_decides_when_there_is_one() {
        let world = FakeWorld::with_authz(TestAuthz::Phase1);
        let (drive, _) = world.personal_drive("alice").await;
        let alice = world.ctx("alice");

        let postgres = select(world.authz.clone(), world.uow.clone(), None);
        let level = postgres.drive_access(&alice, drive.id).await.unwrap();
        assert_eq!(level, Some(Access::Manage));

        let graph = Arc::new(FakeRebac::default());
        let pyloros = select(world.authz.clone(), world.uow.clone(), Some(graph.clone()));
        let level = pyloros.drive_access(&alice, drive.id).await.unwrap();
        assert_eq!(level, None, "the empty graph has the final say");
        assert_eq!(graph.calls(), 1);
    }

    fn unreachable_db() -> Database {
        Database::connect_lazy(&DbSettings {
            url: "postgres://nobody@127.0.0.1:1/none".into(),
            max_connections: 1,
        })
        .unwrap()
    }

    #[test]
    fn the_quiet_period_covers_the_whole_delivery() {
        let mut config = Config::default();
        config.authz.pyloros.write_timeout_ms = 2000;
        assert_eq!(quiet_period(&config), Duration::from_secs(3));
    }

    #[tokio::test]
    async fn a_zero_ttl_disables_the_cache() {
        let mut config = Config::default();
        config.authz.cache_ttl_seconds = 0;
        let graph: Arc<dyn RebacPort> = Arc::new(FakeRebac::default());
        let wired = decision_cache(&config, &unreachable_db(), graph.clone());
        assert!(Arc::ptr_eq(&wired, &graph));
    }

    #[tokio::test]
    async fn the_cache_wraps_the_graph() {
        let graph: Arc<dyn RebacPort> = Arc::new(FakeRebac::default());
        let wired = decision_cache(&Config::default(), &unreachable_db(), graph.clone());
        assert!(!Arc::ptr_eq(&wired, &graph));
    }
}
