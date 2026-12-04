//! Authorization: the interim drive-membership rule (design D5) over Postgres. Phase 2 swaps in
//! the Pyloros `ReBAC` adapter here; see `docs/authz.md`.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::authz::{CacheInvalidator, CachedRebac};
use rustdrive_application::ports::{AuthzPort, RebacPort};
use rustdrive_postgres::{Database, PgAuthz};

use crate::config::Config;

pub fn authz(db: &Database) -> Arc<dyn AuthzPort> {
    Arc::new(PgAuthz::new(db))
}

/// How long the outbox's request-path lease outlives `authz.pyloros.write_timeout_ms` (design
/// D-2.4): the commit and the claim transaction come before the delivery starts. Keep it equal
/// to the outbox's margin.
pub const DELIVERY_MARGIN: Duration = Duration::from_secs(1);

/// The decision cache (decision B7) in front of `graph`. A background task follows the event
/// bus and clears a tenant when another node changes its graph, with a quiet period covering
/// the request path's whole delivery (`write_timeout_ms` plus [`DELIVERY_MARGIN`]).
/// `authz.cache_ttl_seconds = 0` disables the cache. Needs a Tokio runtime.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "wired over the Pyloros RebacPort by W2-AUTHZ")
)]
pub fn decision_cache(
    config: &Config,
    db: &Database,
    graph: Arc<dyn RebacPort>,
) -> Arc<dyn RebacPort> {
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
    use rustdrive_application::fakes::FakeRebac;
    use rustdrive_postgres::DbSettings;

    use super::*;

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
