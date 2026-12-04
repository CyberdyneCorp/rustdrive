//! The per-tenant, hash-chained audit log (decision A3).
//!
//! Commit transactions only flag events `audited`. A singleton writer reads those events in
//! commit order and appends chain entries through this port, which connects with the audit
//! database role (`database.audit_url`): the only role allowed to INSERT into `audit_log`.

use std::fmt;

use async_trait::async_trait;
use rustdrive_domain::{Event, EventSeq, SubjectId, TenantId, Timestamp};
use serde_json::{Map, Value};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

/// One chain entry: `entry_hash = SHA-256(prev_hash ‖ JCS(entry))`.
#[derive(Debug, Clone, PartialEq)]
pub struct AuditEntry {
    pub tenant: TenantId,
    /// 1, 2, 3, ... per tenant, without gaps.
    pub seq: i64,
    /// The event this entry derives from.
    pub event_seq: EventSeq,
    pub prev_hash: Vec<u8>,
    pub entry_hash: Vec<u8>,
    pub actor: Option<SubjectId>,
    pub action: String,
    pub target: Option<String>,
    pub payload: Map<String, Value>,
    pub at: Timestamp,
}

/// The last entry of a tenant's chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainHead {
    pub seq: i64,
    pub hash: Vec<u8>,
}

/// A tenant whose newest entries have no signed checkpoint yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsignedHead {
    pub tenant: TenantId,
    pub head: ChainHead,
    /// Sequence of the newest checkpoint; 0 when the tenant has none.
    pub signed_seq: i64,
    /// Time of the oldest entry after `signed_seq`.
    pub oldest_unsigned_at: Timestamp,
}

/// A signed chain head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkpoint {
    pub tenant: TenantId,
    pub seq: i64,
    pub entry_hash: Vec<u8>,
    pub signature: Vec<u8>,
    pub kms_key_id: String,
    pub at: Timestamp,
}

#[async_trait]
pub trait AuditLog: Send + Sync + fmt::Debug {
    /// The newest event already turned into an entry (any tenant); the writer resumes after it.
    async fn last_event_seq(&self) -> Result<Option<EventSeq>, AppError>;

    /// Audited events with `seq > after` that are committed and not yet in the chain, in
    /// sequence order. An event whose transaction is still in flight is left for a later call,
    /// so a late commit with a lower sequence number is never skipped.
    async fn pending_events(&self, after: EventSeq, limit: u16) -> Result<Vec<Event>, AppError>;

    async fn head(&self, tenant: TenantId) -> Result<Option<ChainHead>, AppError>;

    /// Appends entries atomically. Fails on a sequence gap or a duplicate event.
    async fn append(&self, entries: &[AuditEntry]) -> Result<(), AppError>;

    /// Entries with `seq >= from`, ascending.
    async fn entries(
        &self,
        tenant: TenantId,
        from: i64,
        page: &PageRequest,
    ) -> Result<Page<AuditEntry>, AppError>;

    async fn add_checkpoint(&self, checkpoint: &Checkpoint) -> Result<(), AppError>;

    /// Every tenant whose chain head is newer than its last checkpoint.
    async fn unsigned_heads(&self) -> Result<Vec<UnsignedHead>, AppError>;

    /// Checkpoints with `seq >= from`, ascending.
    async fn checkpoints(&self, tenant: TenantId, from: i64) -> Result<Vec<Checkpoint>, AppError>;
}
