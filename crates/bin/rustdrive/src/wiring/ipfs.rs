//! The IPFS pin jobs (phase 6, decisions C2 and C6).
//!
//! Placeholder (W1-CORE): the kinds and the singleton are registered, every job is retried and
//! the sweep does nothing. W2-IPFS-PIN replaces them with `ipfs.pin`, `ipfs.unpin` and
//! `ipfs.orphan_sweep`.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::jobs::{JobRegistry, PendingJob, PendingSingleton};
use rustdrive_application::usecases::ipfs::{pin, sweep, unpin};
use rustdrive_postgres::Database;

use crate::config::Config;

/// Pins added and checked at once across the cluster: each streams a whole blob.
pub const MAX_RUNNING_PINS: u32 = 4;

/// Registers `ipfs.pin`, `ipfs.unpin` and `ipfs.orphan_sweep`.
pub fn register(
    registry: &mut JobRegistry,
    _config: &Config,
    _db: &Database,
) -> anyhow::Result<()> {
    registry.register(Arc::new(PendingJob::new(pin::KIND)), MAX_RUNNING_PINS)?;
    registry.register(Arc::new(PendingJob::new(unpin::KIND)), MAX_RUNNING_PINS)?;
    let sweep = PendingSingleton::new(sweep::NAME, Duration::from_hours(1));
    registry.register_singleton(Arc::new(sweep))?;
    Ok(())
}
