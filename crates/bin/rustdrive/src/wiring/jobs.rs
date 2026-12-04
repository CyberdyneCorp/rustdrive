//! The worker role's job runner, handler registry and singleton lock.
//!
//! Streams that add a job kind or a singleton task register it in [`registry`], one line each:
//! `registry.register(Arc::new(PurgeHandler::new(..)), 1)?;` or
//! `registry.register_singleton(Arc::new(TrashPurge::new(..)))?;`.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::jobs::{Backoff, JobRegistry, JobRunner, WorkerSettings};
use rustdrive_application::ports::SingletonLock;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_postgres::{Database, PgSingletonLock};

use crate::config::Config;
use crate::worker::LoopSettings;

/// Every job kind and singleton task this build runs.
#[allow(
    clippy::unnecessary_wraps,
    reason = "registration is fallible once handlers are added"
)]
pub fn registry(_config: &Config, _db: &Database) -> anyhow::Result<JobRegistry> {
    let registry = JobRegistry::new();
    Ok(registry)
}

pub fn runner(config: &Config, db: &Database) -> anyhow::Result<JobRunner> {
    Ok(JobRunner::new(
        super::postgres::unit_of_work(db),
        Arc::new(SystemClock),
        Arc::new(registry(config, db)?),
        WorkerSettings {
            worker_id: worker_id(),
            lease: Duration::from_secs(config.jobs.lease_seconds.max(1)),
            backoff: Backoff::default(),
        },
    ))
}

pub fn singleton_lock(db: &Database) -> Arc<dyn SingletonLock> {
    Arc::new(PgSingletonLock::new(db))
}

pub fn loop_settings(config: &Config) -> LoopSettings {
    LoopSettings {
        concurrency: usize::try_from(config.jobs.concurrency).unwrap_or(1),
        poll_interval: Duration::from_millis(config.jobs.poll_interval_ms),
    }
}

/// `host:pid:start-time`, unique per worker process; recorded as the holder of leased jobs.
fn worker_id() -> String {
    let host = std::env::var("HOSTNAME").unwrap_or_else(|_| "worker".into());
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();
    format!("{host}:{}:{started}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_ids_name_the_process() {
        let id = worker_id();
        assert!(id.contains(&format!(":{}:", std::process::id())), "{id}");
    }

    #[test]
    fn loop_settings_come_from_the_jobs_section() {
        let mut config = Config::default();
        config.jobs.concurrency = 7;
        config.jobs.poll_interval_ms = 250;
        let settings = loop_settings(&config);
        assert_eq!(settings.concurrency, 7);
        assert_eq!(settings.poll_interval, Duration::from_millis(250));
    }
}
