//! The audit chain store and its singleton writer (decision A3).
//!
//! - [`audit_log`]: reads for the admin endpoints, over `database.url` (the API role may read
//!   the audit tables but never write them).
//! - [`audit_writer`] and [`WriterTask`]: the chain writer, over `database.audit_url` (the
//!   only role the database lets append), a singleton ticking on `jobs.poll_interval_ms`.

use std::sync::Arc;
use std::time::Duration;

use anyhow::anyhow;
use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::audit::{AuditWriter, DEFAULT_BATCH, WRITER_LOCK, WriterSettings};
use rustdrive_application::jobs::SingletonTask;
use rustdrive_application::ports::audit_log::{
    AuditEntry, ChainHead, Checkpoint, PendingEvent, UnsignedHead,
};
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::page::{Page, PageRequest};
use rustdrive_application::ports::singleton_lock::SingletonGuard;
use rustdrive_application::ports::{AuditLog, Kms, SingletonLock};
use rustdrive_domain::TenantId;
use rustdrive_postgres::{Database, DbSettings, PgAuditLog};

use super::unavailable_in_build;
use crate::config::Config;

/// Connections of the read pool behind the admin endpoints.
const READ_CONNECTIONS: u32 = 2;
/// Connections of the writer's pool: it works sequentially.
const WRITER_CONNECTIONS: u32 = 2;

pub fn audit_log(config: &Config) -> Arc<dyn AuditLog> {
    match connect(config.database_url(), READ_CONNECTIONS) {
        Ok(log) => Arc::new(log),
        Err(err) => {
            tracing::warn!(error = %err, "audit log unavailable");
            Arc::new(PendingAuditLog)
        }
    }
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

/// The singleton chain writer over `database.audit_url` (else `database.url`).
pub fn audit_writer(
    config: &Config,
    lock: Arc<dyn SingletonLock>,
    kms: Arc<dyn Kms>,
) -> anyhow::Result<AuditWriter> {
    let log = connect(config.audit_database_url(), WRITER_CONNECTIONS)?;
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

/// Answers 503 when the audit database settings are unusable.
#[derive(Debug)]
struct PendingAuditLog;

#[async_trait]
impl AuditLog for PendingAuditLog {
    async fn pending_events(&self, _limit: u16) -> Result<Vec<PendingEvent>, AppError> {
        Err(unavailable_in_build("the audit log"))
    }

    async fn head(&self, _tenant: TenantId) -> Result<Option<ChainHead>, AppError> {
        Err(unavailable_in_build("the audit log"))
    }

    async fn append(&self, _entries: &[AuditEntry]) -> Result<(), AppError> {
        Err(unavailable_in_build("the audit log"))
    }

    async fn entries(
        &self,
        _tenant: TenantId,
        _from: i64,
        _page: &PageRequest,
    ) -> Result<Page<AuditEntry>, AppError> {
        Err(unavailable_in_build("the audit log"))
    }

    async fn add_checkpoint(&self, _checkpoint: &Checkpoint) -> Result<(), AppError> {
        Err(unavailable_in_build("the audit log"))
    }

    async fn unsigned_heads(&self) -> Result<Vec<UnsignedHead>, AppError> {
        Err(unavailable_in_build("the audit log"))
    }

    async fn checkpoints(
        &self,
        _tenant: TenantId,
        _from: i64,
    ) -> Result<Vec<Checkpoint>, AppError> {
        Err(unavailable_in_build("the audit log"))
    }
}
