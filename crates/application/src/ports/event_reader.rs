//! Reads the event log in commit order. Reached through [`crate::uow::Tx::event_reader`].
//!
//! Sequence numbers are assigned at insert, but transactions commit in another order. Readers
//! therefore stop at the safe watermark: no transaction that could still commit a lower
//! sequence number is in flight (`events.xid` against `pg_snapshot_xmin`).

use async_trait::async_trait;
use rustdrive_domain::{DriveId, Event, EventSeq, TenantId, Timestamp};

use crate::error::AppError;

/// Events of one tenant in `(after, up_to]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventQuery {
    pub tenant: TenantId,
    pub after: EventSeq,
    /// Normally the safe watermark.
    pub up_to: EventSeq,
    /// Only these drives; `None` for all. Tenant-level events (no drive) are excluded when set.
    pub drives: Option<Vec<DriveId>>,
    pub limit: u16,
}

#[async_trait]
pub trait EventReader: Send {
    /// The highest sequence below which every event is committed or rolled back.
    async fn safe_watermark(&mut self) -> Result<EventSeq, AppError>;

    /// Matching events in sequence order.
    async fn read(&mut self, query: &EventQuery) -> Result<Vec<Event>, AppError>;

    /// The oldest event of `tenant` still retained; cursors before it get 410.
    async fn oldest(&mut self, tenant: TenantId) -> Result<Option<EventSeq>, AppError>;

    /// Deletes up to `limit` events older than `before` in any tenant (retention). Returns how
    /// many were deleted.
    async fn purge_before(&mut self, before: Timestamp, limit: u32) -> Result<u64, AppError>;
}
