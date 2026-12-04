//! Relationship delivery (design D-2.4): the request path's [`Relationships`], the outbox relay
//! and the one-off `rebac_backfill` job.
//!
//! Without a graph (`authz.backend = "postgres"`) use cases still enqueue their relationships,
//! nothing delivers them, and the backfill enqueues those of older data; a later switch to
//! Pyloros delivers everything in order.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::jobs::JobRegistry;
use rustdrive_application::outbox::{
    DeliveryTiming, OutboxPrune, OutboxRelay, RebacBackfill, Relationships,
};
use rustdrive_application::ports::RebacPort;
use rustdrive_postgres::Database;

use crate::config::Config;

/// The delivery window and lease from `authz.pyloros.write_timeout_ms`.
pub fn timing(config: &Config) -> DeliveryTiming {
    let timeout = Duration::from_millis(config.authz.pyloros.write_timeout_ms.max(1));
    DeliveryTiming::from_write_timeout(timeout)
}

/// The request path's writes, delivered to `graph` (the API node's cached graph, see
/// [`super::authz::graph`]) when there is one.
pub fn relationships(
    config: &Config,
    db: &Database,
    graph: Option<Arc<dyn RebacPort>>,
) -> Relationships {
    let uow = super::postgres::unit_of_work(db);
    match graph {
        Some(graph) => Relationships::new(graph, uow, timing(config)),
        None => Relationships::without_graph(uow),
    }
}

/// Registers the backfill and the prune, and the relay when there is a graph to deliver to.
pub fn register(registry: &mut JobRegistry, config: &Config, db: &Database) -> anyhow::Result<()> {
    let uow = super::postgres::unit_of_work(db);
    registry.register_singleton(Arc::new(RebacBackfill::new(uow.clone())))?;
    registry.register_singleton(Arc::new(OutboxPrune::new(uow.clone())))?;
    if let Some(graph) = super::authz::rebac(config)? {
        registry.register_singleton(Arc::new(OutboxRelay::new(graph, uow, timing(config))))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lease_outlives_the_configured_write_timeout() {
        let mut config = Config::default();
        config.authz.pyloros.write_timeout_ms = 1500;
        let timing = timing(&config);
        assert_eq!(timing.write_timeout, Duration::from_millis(1500));
        assert!(timing.lease > timing.write_timeout * 2);
    }
}
