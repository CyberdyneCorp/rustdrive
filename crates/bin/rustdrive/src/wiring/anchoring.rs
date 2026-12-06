//! Audit checkpoint anchoring (phase 6, decision C13) and the confirmation-token purge (C8).
//!
//! Placeholder (W1-CORE) for the anchoring: the kind and the singleton are registered, every
//! job is retried and the scan does nothing; W2-ANCHOR replaces them with `audit.anchor` and
//! `audit.anchor_scan`. `confirmations.purge` is complete.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::confirmations::ConfirmationPurge;
use rustdrive_application::jobs::{JobRegistry, PendingJob, PendingSingleton};
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::usecases::anchoring;
use rustdrive_postgres::Database;

use crate::config::Config;

/// Registers `audit.anchor`, `audit.anchor_scan` and `confirmations.purge`.
pub fn register(registry: &mut JobRegistry, _config: &Config, db: &Database) -> anyhow::Result<()> {
    registry.register(Arc::new(PendingJob::new(anchoring::ANCHOR_KIND)), 2)?;
    let scan = PendingSingleton::new(anchoring::SCAN_NAME, Duration::from_mins(1));
    registry.register_singleton(Arc::new(scan))?;
    let purge = ConfirmationPurge::new(super::postgres::unit_of_work(db), Arc::new(SystemClock));
    registry.register_singleton(Arc::new(purge))?;
    Ok(())
}
