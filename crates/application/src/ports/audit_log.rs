//! The per-tenant, hash-chained audit log (decision A3).
//!
//! Commit transactions only flag events `audited`. A singleton writer reads those events once
//! they are committed and appends chain entries through this port, which connects with the
//! audit database role (`database.audit_url`): the only role allowed to INSERT into
//! `audit_log`.

use std::fmt;

use async_trait::async_trait;
use rustdrive_domain::{DriveId, Event, EventSeq, NodeId, SubjectId, TenantId, Timestamp};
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

/// A committed audited event that is not in the chain yet.
///
/// `kind` stays the stored string: the writer never needs the enum, and a kind this build does
/// not know (written by a newer node during a rolling upgrade) must not stall the chain.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingEvent {
    pub seq: EventSeq,
    pub tenant: TenantId,
    pub drive: Option<DriveId>,
    pub node: Option<NodeId>,
    pub actor: Option<SubjectId>,
    pub kind: String,
    pub payload: Map<String, Value>,
    pub at: Timestamp,
}

impl From<&Event> for PendingEvent {
    fn from(event: &Event) -> Self {
        Self {
            seq: event.seq,
            tenant: event.tenant,
            drive: event.drive,
            node: event.node,
            actor: event.actor.clone(),
            kind: event.kind.as_str().to_owned(),
            payload: event.payload.clone(),
            at: event.at,
        }
    }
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
    /// Up to `limit` audited events that are committed and not yet in the chain, in sequence
    /// order. An event whose transaction is still in flight is left for a later call, so a
    /// late commit with a lower sequence number is never skipped. The cost is bounded by the
    /// number of pending events, not by the history.
    async fn pending_events(&self, limit: u16) -> Result<Vec<PendingEvent>, AppError>;

    async fn head(&self, tenant: TenantId) -> Result<Option<ChainHead>, AppError>;

    /// Appends entries atomically and takes their events off the pending list. Fails on a
    /// sequence gap or a duplicate event.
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
