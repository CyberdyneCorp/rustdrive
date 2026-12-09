//! Periodic audit-chain verification (phase 7, decision S14).
//!
//! Placeholder (W1-CORE): the `audit.verify` singleton is registered and its ticks do nothing.
//! W2-AUDIT-VERIFY replaces it with the incremental verification that feeds
//! `rustdrive_audit_verify_failures_total` and writes `audit.verify_failed`.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::jobs::{JobRegistry, PendingSingleton};
use rustdrive_postgres::Database;

use crate::config::Config;

/// Verifies each tenant's chain from its last verified entry (every 15 minutes).
pub const NAME: &str = "audit.verify";

/// Registers `audit.verify`.
pub fn register(
    registry: &mut JobRegistry,
    _config: &Config,
    _db: &Database,
) -> anyhow::Result<()> {
    let verify = PendingSingleton::new(NAME, Duration::from_mins(15));
    registry.register_singleton(Arc::new(verify))?;
    Ok(())
}
