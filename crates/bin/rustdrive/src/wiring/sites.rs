//! The site build jobs (phase 6, decisions C15, C18 and C19).
//!
//! Placeholder (W1-CORE): the kinds and the singleton are registered, every job is retried and
//! the republish does nothing. W2-SITES-BUILD replaces them with `site.build`,
//! `site.unpublish` and `sites.ipns_republish`.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::jobs::{JobRegistry, PendingJob, PendingSingleton};
use rustdrive_application::usecases::sites::{build, ipns};
use rustdrive_postgres::Database;

use crate::config::Config;

/// Builds at once across the cluster: each decrypts and uploads a whole snapshot.
pub const MAX_RUNNING_BUILDS: u32 = 2;

/// Registers `site.build`, `site.unpublish` and `sites.ipns_republish`.
pub fn register(
    registry: &mut JobRegistry,
    _config: &Config,
    _db: &Database,
) -> anyhow::Result<()> {
    registry.register(Arc::new(PendingJob::new(build::KIND)), MAX_RUNNING_BUILDS)?;
    let unpublish = PendingJob::new(ipns::UNPUBLISH_KIND);
    registry.register(Arc::new(unpublish), MAX_RUNNING_BUILDS)?;
    let republish = PendingSingleton::new(ipns::REPUBLISH_NAME, Duration::from_hours(12));
    registry.register_singleton(Arc::new(republish))?;
    Ok(())
}
