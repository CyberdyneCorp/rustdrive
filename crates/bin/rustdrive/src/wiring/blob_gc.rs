//! Blob garbage collection (phase 7, decisions S8, S9 and S11): the `blob.gc` and
//! `blob.reconcile` singletons over the `content::gc` use cases, run with the `gc.*` settings,
//! the S3 blob store and the phase-6 holds (`PgBlobHolds`). `gc.mode = "off"` keeps both
//! registered (the lock pool is sized for them) and makes their ticks do nothing.

use std::num::NonZeroU16;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use rustdrive_application::content::gc::{
    BlobGc, BlobReconcile, GcDeps, GcMode, GcSettings, register_metrics,
};
use rustdrive_application::jobs::JobRegistry;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::retention::AutomaticDeletion;
use rustdrive_postgres::{Database, PgBlobHolds};

use crate::config::gc::GcMode as ConfiguredMode;
use crate::config::{Config, GcConfig};

/// Registers `blob.gc` (every 5 minutes: claims unreferenced blobs past their grace period
/// and deletes them) and `blob.reconcile` (every 6 hours: compares the store with the
/// rows), and exposes their metrics at zero. Both run dry while `automatic` is stopped.
pub fn register(
    registry: &mut JobRegistry,
    config: &Config,
    db: &Database,
    automatic: &Arc<AutomaticDeletion>,
) -> anyhow::Result<()> {
    let deps = GcDeps {
        uow: super::postgres::unit_of_work(db),
        store: Arc::new(super::blob::blob_store(config)?),
        clock: Arc::new(SystemClock),
        holds: Arc::new(PgBlobHolds),
        settings: settings(&config.gc)?,
    };
    register_metrics();
    registry.register_singleton(Arc::new(
        BlobGc::new(deps.clone()).with_automatic(automatic.clone()),
    ))?;
    registry.register_singleton(Arc::new(
        BlobReconcile::new(deps).with_automatic(automatic.clone()),
    ))?;
    Ok(())
}

/// The use cases' settings from `gc.*` (validated at startup).
fn settings(gc: &GcConfig) -> anyhow::Result<GcSettings> {
    let mode = match gc.mode {
        ConfiguredMode::Off => GcMode::Off,
        ConfiguredMode::DryRun => GcMode::DryRun,
        ConfiguredMode::Enforce => GcMode::Enforce,
    };
    let batch = u16::try_from(gc.batch)
        .ok()
        .and_then(NonZeroU16::new)
        .context("gc.batch must be between 1 and 10000")?;
    Ok(GcSettings {
        mode,
        grace: Duration::from_hours(gc.grace_hours),
        batch,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_follow_the_gc_section() {
        let gc = GcConfig {
            mode: ConfiguredMode::Enforce,
            grace_hours: 48,
            batch: 50,
        };
        let s = settings(&gc).unwrap();
        assert_eq!(s.mode, GcMode::Enforce);
        assert_eq!(s.grace, Duration::from_hours(48));
        assert_eq!(s.batch.get(), 50);
        let defaults = settings(&GcConfig::default()).unwrap();
        assert_eq!(
            defaults,
            GcSettings::default(),
            "same defaults on both sides"
        );
        let off = GcConfig {
            mode: ConfiguredMode::Off,
            ..GcConfig::default()
        };
        assert_eq!(settings(&off).unwrap().mode, GcMode::Off);
    }

    #[test]
    fn a_batch_outside_the_use_case_range_is_refused() {
        for batch in [0, 70_000] {
            let gc = GcConfig {
                batch,
                ..GcConfig::default()
            };
            let err = settings(&gc).unwrap_err().to_string();
            assert!(err.contains("gc.batch"), "{err}");
        }
    }
}
