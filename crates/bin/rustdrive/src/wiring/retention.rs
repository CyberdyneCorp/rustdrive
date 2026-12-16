//! Retention on the worker (change `retention-legal-hold-worm`, group 3): the `trash.purge` and
//! `versions.prune` singletons by policy, and the switch that stops them and blob GC while
//! `retention.paused` is set or the clocks disagree.

use std::sync::Arc;

use rustdrive_application::jobs::JobRegistry;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::retention::{AutomaticDeletion, metrics};
use rustdrive_application::usecases::tree::TrashPurge;
use rustdrive_application::usecases::versions::VersionPrune;
use rustdrive_postgres::Database;

use crate::config::Config;

/// The switch of the shard `db`, shared by its jobs and its metrics.
pub fn automatic(config: &Config, db: &Database) -> Arc<AutomaticDeletion> {
    Arc::new(AutomaticDeletion::new(
        super::postgres::unit_of_work(db),
        Arc::new(SystemClock),
        config.app_settings().retention,
        db.shard().clone(),
    ))
}

/// Registers the trash purge (every 15 minutes) and version pruning (every
/// `retention.prune_interval_seconds`), and exposes the retention counters at zero.
pub fn register(
    registry: &mut JobRegistry,
    config: &Config,
    db: &Database,
    automatic: &Arc<AutomaticDeletion>,
) -> anyhow::Result<()> {
    let settings = config.app_settings();
    let levels = settings.quotas.levels;
    let uow = super::postgres::unit_of_work(db);
    let clock = Arc::new(SystemClock);
    metrics::register_worker_metrics();
    registry.register_singleton(Arc::new(
        TrashPurge::new(uow.clone(), clock.clone(), settings.trash_retention)
            .with_levels(levels.clone())
            .with_automatic(automatic.clone()),
    ))?;
    registry.register_singleton(Arc::new(
        VersionPrune::new(uow, clock, settings.retention.prune_interval)
            .with_levels(levels)
            .with_automatic(automatic.clone()),
    ))?;
    Ok(())
}

/// Refreshes the shard's pause, clock skew and hold gauges when the worker is scraped (at most
/// every 15 seconds).
pub fn export_metrics(automatic: Arc<AutomaticDeletion>) {
    rustdrive_http::metrics::on_scrape(move || {
        let automatic = automatic.clone();
        Box::pin(async move {
            if let Err(err) = automatic.refresh_metrics().await {
                tracing::warn!(error = ?err, "refreshing the retention metrics failed");
            }
        })
    });
}
