//! The operator use cases' services (tui-console K13): for the api role with
//! `operator.enabled` ([`api_services`]), and for the `rustdrive admin` commands
//! ([`cli_services`]).
//!
//! Both read the catalog and the shards through the Postgres `CatalogAdmin` and `ShardAdmin`;
//! neither holds a tenant's services.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::operator::{
    API_SHARD_TIMEOUT, AnswerCache, NodeInfo, OperatorContext, OperatorLimit, OperatorServices,
    OperatorShard,
};
use rustdrive_application::ports::clock::{Clock, SystemClock};
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::tenancy::reports::SHARD_TIMEOUT;
use rustdrive_domain::Rate;
use rustdrive_postgres::catalog::admin::CatalogAdmin;
use rustdrive_postgres::catalog::{CatalogDb, PgTenantDirectory};
use rustdrive_postgres::shard_admin::ShardAdmin;
use rustdrive_postgres::shard_probe::ShardProbe;

use super::postgres::NodeShards;
use super::rate_limiter::rate_limiter;
use crate::config::Config;

/// The api role's operator services: every served shard's reports and readiness probe, the
/// answer cache and the per-subject limit. `None` unless `operator.enabled`.
pub fn api_services(
    config: &Config,
    shards: &NodeShards,
    roles: Vec<String>,
) -> Option<Arc<OperatorServices>> {
    if !config.operator.enabled {
        return None;
    }
    let catalog = shards.catalog_db();
    let served = shards
        .shards()
        .iter()
        .map(|s| OperatorShard {
            id: s.id().clone(),
            reports: Arc::new(ShardAdmin::new(&s.db)),
            probe: Some(Arc::new(ShardProbe::one_of_many(
                s.db.clone(),
                s.health.clone(),
            ))),
        })
        .collect();
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let limit = OperatorLimit {
        limiter: rate_limiter(catalog),
        rate: Rate::per_minute(config.operator.rate_per_minute),
    };
    Some(Arc::new(OperatorServices {
        shard_timeout: API_SHARD_TIMEOUT,
        probe_timeout: Duration::from_millis(config.api.probe_timeout_ms),
        node: NodeInfo {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            roles,
            started_at: clock.now(),
        },
        cache: AnswerCache::new(config.operator.cache_ttl()),
        limit: Some(limit),
        ..base(catalog, served, clock)
    }))
}

/// The `rustdrive admin` commands' services over `catalog` and `shards` (no probes): no cache
/// and no limit, and the commands' longer shard timeout.
pub fn cli_services(catalog: &CatalogDb, shards: Vec<OperatorShard>) -> OperatorServices {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    OperatorServices {
        node: NodeInfo {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            roles: Vec::new(),
            started_at: clock.now(),
        },
        ..base(catalog, shards, clock)
    }
}

/// The operator running a `rustdrive admin` command on a host holding the database
/// credentials (`cli:<login>`).
pub fn cli_operator() -> OperatorContext {
    let user = std::env::var("USER").unwrap_or_else(|_| "operator".to_owned());
    OperatorContext::trusted_host(format!("cli:{user}"))
}

fn base(
    catalog: &CatalogDb,
    shards: Vec<OperatorShard>,
    clock: Arc<dyn Clock>,
) -> OperatorServices {
    OperatorServices {
        catalog: Arc::new(CatalogAdmin::new(catalog)),
        directory: Arc::new(PgTenantDirectory::new(catalog, Arc::new(UuidV7Ids))),
        shards,
        shard_timeout: SHARD_TIMEOUT,
        probe_timeout: Duration::from_secs(2),
        node: NodeInfo {
            version: String::new(),
            roles: Vec::new(),
            started_at: clock.now(),
        },
        clock,
        cache: AnswerCache::disabled(),
        limit: None,
    }
}
