//! Blob garbage collection (phase 7, decisions S8, S9 and S11).
//!
//! Placeholder (W1-CORE): the `blob.gc` and `blob.reconcile` singletons are registered and their
//! ticks do nothing. W2-GC-HOLDS replaces them with the `content::gc` use cases, run with the
//! `gc.*` settings and the phase-6 holds.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::jobs::{JobRegistry, PendingSingleton};
use rustdrive_postgres::Database;

use crate::config::Config;

/// Claims unreferenced blobs past their grace period and deletes them (every 5 minutes).
pub const GC_NAME: &str = "blob.gc";
/// Blob-store objects are compared with blob rows (every 6 hours).
pub const RECONCILE_NAME: &str = "blob.reconcile";

/// Registers `blob.gc` and `blob.reconcile`.
pub fn register(
    registry: &mut JobRegistry,
    _config: &Config,
    _db: &Database,
) -> anyhow::Result<()> {
    let gc = PendingSingleton::new(GC_NAME, Duration::from_mins(5));
    registry.register_singleton(Arc::new(gc))?;
    let reconcile = PendingSingleton::new(RECONCILE_NAME, Duration::from_hours(6));
    registry.register_singleton(Arc::new(reconcile))?;
    Ok(())
}
