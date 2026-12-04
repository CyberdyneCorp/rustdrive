//! The audit chain store and its singleton writer (decision A3).
//!
//! - [`audit_log`]: reads for the admin endpoints, over `database.url` (the API role may read
//!   the audit tables but never write them).
//! - [`audit_writer`] and [`run_writer`]: the chain writer, over `database.audit_url` (the
//!   only role the database lets append), ticking on `jobs.poll_interval_ms`.

use std::sync::Arc;
use std::time::Duration;

use anyhow::anyhow;
use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::audit::{AuditWriter, CheckpointPolicy, WriterSettings};
use rustdrive_application::ports::audit_log::{AuditEntry, ChainHead, Checkpoint, UnsignedHead};
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::page::{Page, PageRequest};
use rustdrive_application::ports::{AuditLog, Kms, SingletonLock};
use rustdrive_domain::{Event, EventSeq, TenantId};
use rustdrive_postgres::{Database, DbSettings, PgAuditLog};
use tokio::sync::watch;

use super::not_wired;
use crate::config::Config;

/// Connections of the read pool behind the admin endpoints.
const READ_CONNECTIONS: u32 = 2;
/// Connections of the writer's pool: it works sequentially.
const WRITER_CONNECTIONS: u32 = 2;
/// Events appended per round trip.
const WRITER_BATCH: u16 = 500;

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
#[allow(
    dead_code,
    reason = "started by the worker runtime once the Postgres SingletonLock lands (W2-JOBS)"
)]
pub fn audit_writer(
    config: &Config,
    lock: Arc<dyn SingletonLock>,
    kms: Arc<dyn Kms>,
) -> anyhow::Result<AuditWriter> {
    let log = connect(config.audit_database_url(), WRITER_CONNECTIONS)?;
    let settings = WriterSettings {
        batch: WRITER_BATCH,
        checkpoints: CheckpointPolicy {
            every_entries: config.audit.checkpoint_every_entries,
            every: Duration::from_secs(config.audit.checkpoint_every_seconds),
        },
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

/// Ticks `writer` every `interval` until `stop` turns true. A failed tick is logged and
/// retried at the next one; the chain itself refuses gaps and forks.
#[allow(
    dead_code,
    reason = "started by the worker runtime once the Postgres SingletonLock lands (W2-JOBS)"
)]
pub async fn run_writer(writer: AuditWriter, interval: Duration, mut stop: watch::Receiver<bool>) {
    loop {
        if let Err(err) = writer.tick().await {
            tracing::warn!(error = %err, "audit writer tick failed");
        }
        tokio::select! {
            _ = stop.wait_for(|stopped| *stopped) => return,
            () = tokio::time::sleep(interval) => {}
        }
    }
}

/// Answers 503 when the audit database settings are unusable.
#[derive(Debug)]
struct PendingAuditLog;

#[async_trait]
impl AuditLog for PendingAuditLog {
    async fn last_event_seq(&self) -> Result<Option<EventSeq>, AppError> {
        Err(not_wired("the audit log"))
    }

    async fn pending_events(&self, _after: EventSeq, _limit: u16) -> Result<Vec<Event>, AppError> {
        Err(not_wired("the audit log"))
    }

    async fn head(&self, _tenant: TenantId) -> Result<Option<ChainHead>, AppError> {
        Err(not_wired("the audit log"))
    }

    async fn append(&self, _entries: &[AuditEntry]) -> Result<(), AppError> {
        Err(not_wired("the audit log"))
    }

    async fn entries(
        &self,
        _tenant: TenantId,
        _from: i64,
        _page: &PageRequest,
    ) -> Result<Page<AuditEntry>, AppError> {
        Err(not_wired("the audit log"))
    }

    async fn add_checkpoint(&self, _checkpoint: &Checkpoint) -> Result<(), AppError> {
        Err(not_wired("the audit log"))
    }

    async fn unsigned_heads(&self) -> Result<Vec<UnsignedHead>, AppError> {
        Err(not_wired("the audit log"))
    }

    async fn checkpoints(
        &self,
        _tenant: TenantId,
        _from: i64,
    ) -> Result<Vec<Checkpoint>, AppError> {
        Err(not_wired("the audit log"))
    }
}
