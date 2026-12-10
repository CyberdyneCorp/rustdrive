//! The audit chain store and its singleton writer (decision A3), per shard (phase 8, T11).
//!
//! - [`audit_log`]: reads for the admin endpoints, over the shard's primary pool (the API role
//!   may read the audit tables but never write them).
//! - [`audit_writer`] and [`WriterTask`]: the shard's chain writer, over its `audit_url` (the
//!   only role the database lets append), a singleton ticking on `jobs.poll_interval_ms`. Each
//!   shard elects its own writer: the lock lives in the shard's database.

use std::sync::Arc;
use std::time::Duration;

use anyhow::anyhow;
use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::audit::{AuditWriter, DEFAULT_BATCH, WRITER_LOCK, WriterSettings};
use rustdrive_application::jobs::SingletonTask;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::singleton_lock::SingletonGuard;
use rustdrive_application::ports::{AuditLog, Kms, SingletonLock};
use rustdrive_postgres::{Database, DbSettings, PgAuditLog};

use super::postgres::ServedShard;
use crate::config::Config;

/// Connections of the writer's pool: it works sequentially.
pub const WRITER_CONNECTIONS: u32 = 2;

/// The audit reads of the shard `db` (its tenants' chains).
pub fn audit_log(db: &Database) -> Arc<dyn AuditLog> {
    Arc::new(PgAuditLog::new(db))
}

/// The audit log over `url`, connecting lazily.
pub fn connect(url: Option<&str>, max_connections: u32) -> anyhow::Result<PgAuditLog> {
    let url = url.ok_or_else(|| anyhow!("database.url is not set"))?;
    let db = Database::connect_lazy(&DbSettings {
        url: url.to_owned(),
        max_connections,
    })?;
    Ok(PgAuditLog::new(&db))
}

/// The singleton chain writer of `shard`, over its `audit_url` (else its `url`), whose pool
/// checks the shard's identity like its request pool (T13; migration 1108 lets the writer's
/// role read it).
pub fn audit_writer(
    config: &Config,
    shard: &ServedShard,
    lock: Arc<dyn SingletonLock>,
    kms: Arc<dyn Kms>,
) -> anyhow::Result<AuditWriter> {
    let db = shard.connect(shard.conn.audit_url(), WRITER_CONNECTIONS)?;
    let log = PgAuditLog::new(&db);
    let settings = WriterSettings {
        // `Config::audit_verify_policy` assumes this batch size.
        batch: DEFAULT_BATCH,
        checkpoints: config.checkpoint_policy(),
        signing_key: KmsKeyId(config.kms.signing_key_id.clone()),
    };
    Ok(AuditWriter::new(
        Arc::new(log),
        lock,
        kms,
        Arc::new(SystemClock),
        settings,
    ))
}

/// The writer as a singleton task (`audit.writer`): the worker's singleton loop keeps the lock
/// on one node, which ticks every `interval`, and reports it in `rustdrive_singleton_held`
/// (phase 7, S2). A failed tick is logged and retried at the next one; the chain itself
/// refuses gaps and forks.
#[derive(Debug)]
pub struct WriterTask {
    pub writer: AuditWriter,
    pub interval: Duration,
}

#[async_trait]
impl SingletonTask for WriterTask {
    fn name(&self) -> &str {
        WRITER_LOCK
    }

    fn interval(&self) -> Duration {
        self.interval
    }

    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        self.writer.tick_held(guard).await.map(|_| ())
    }
}
