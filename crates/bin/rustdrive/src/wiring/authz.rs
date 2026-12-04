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

/// The decision cache (decision B7) in front of `graph`. A background task follows the event
/// bus and clears it when another node changes the graph, with a quiet period as long as the
/// outbox's delivery window. `authz.cache_ttl_seconds = 0` disables the cache. Needs a Tokio
/// runtime.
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
    let quiet = Duration::from_millis(config.authz.pyloros.write_timeout_ms);
    let invalidator =
        CacheInvalidator::new(cache.clone(), super::postgres::unit_of_work(db), quiet);
    let bus = super::event_bus::event_bus(db);
    tokio::spawn(invalidator.run(bus, |err| {
        tracing::warn!(error = %err, "decision cache invalidation failed; cache cleared");
    }));
    Arc::new(cache)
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
