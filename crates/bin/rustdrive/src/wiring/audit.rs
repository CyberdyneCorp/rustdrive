//! The audit chain store, reached over `database.audit_url` (decision A3). Placeholder until
//! the Postgres `AuditLog` lands (W2-AUDIT).

use std::sync::Arc;

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::AuditLog;
use rustdrive_application::ports::audit_log::{AuditEntry, ChainHead, Checkpoint};
use rustdrive_application::ports::page::{Page, PageRequest};
use rustdrive_domain::{Event, EventSeq, TenantId};

use super::not_wired;
use crate::config::Config;

pub fn audit_log(_config: &Config) -> Arc<dyn AuditLog> {
    Arc::new(PendingAuditLog)
}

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

    async fn checkpoints(
        &self,
        _tenant: TenantId,
        _from: i64,
    ) -> Result<Vec<Checkpoint>, AppError> {
        Err(not_wired("the audit log"))
    }
}
