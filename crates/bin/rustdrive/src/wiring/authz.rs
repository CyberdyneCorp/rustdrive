//! Authorization: the interim drive-membership rule (design D5) over Postgres, and the Pyloros
//! `ReBAC` adapter for `authz.backend = "pyloros"`; see `docs/authz.md`.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::authz::{CacheInvalidator, CachedRebac};
use rustdrive_application::ports::{AuthzPort, RebacPort};
use rustdrive_auth_pyloros::{PylorosRebac, PylorosRebacConfig};
use rustdrive_postgres::{Database, PgAuthz};

use crate::config::{Config, PylorosAuthzConfig};

pub fn authz(db: &Database) -> Arc<dyn AuthzPort> {
    Arc::new(PgAuthz::new(db))
}

/// The `RebacPort` over Pyloros. `Config::validate` already refused a Pyloros backend without
/// `authz.pyloros.{url,client_id,client_secret}`.
#[allow(
    dead_code,
    reason = "RebacAuthz (W2-AUTHZ) and the outbox (W2-OUTBOX) are built on it"
)]
pub fn pyloros_rebac(config: &PylorosAuthzConfig) -> anyhow::Result<Arc<dyn RebacPort>> {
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

/// The `ReBAC` graph relationship writes are delivered to: the Pyloros adapter when
/// `authz.backend = "pyloros"`. `None` until that adapter is wired here.
pub fn rebac(_config: &Config) -> Option<Arc<dyn RebacPort>> {
    None
}

#[cfg(test)]
mod tests {
    use rustdrive_application::fakes::FakeRebac;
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
