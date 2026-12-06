//! The Arweave archive jobs (phase 6, decisions C10, C12 and C20).
//!
//! Placeholder (W1-CORE): the kinds are registered and every job is retried. W2-ARCHIVE
//! replaces them with `arweave.upload` and `arweave.poll`.

use std::sync::Arc;

use rustdrive_application::jobs::{JobRegistry, PendingJob};
use rustdrive_application::usecases::arweave::{poll, upload};
use rustdrive_postgres::Database;

use crate::config::Config;

/// Uploads at once across the cluster: each streams a whole blob to the bundler or gateway.
pub const MAX_RUNNING_UPLOADS: u32 = 4;
/// Confirmation polls at once across the cluster.
pub const MAX_RUNNING_POLLS: u32 = 8;

/// Registers `arweave.upload` and `arweave.poll`.
pub fn register(
    registry: &mut JobRegistry,
    _config: &Config,
    _db: &Database,
) -> anyhow::Result<()> {
    let upload = PendingJob::new(upload::KIND);
    registry.register(Arc::new(upload), MAX_RUNNING_UPLOADS)?;
    registry.register(Arc::new(PendingJob::new(poll::KIND)), MAX_RUNNING_POLLS)?;
    Ok(())
}
