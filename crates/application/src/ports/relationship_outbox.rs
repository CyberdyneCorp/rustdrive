//! Relationship writes waiting for delivery to the `ReBAC` graph (`relationship_outbox`,
//! design D-2.4, decisions B3 and B4). Reached through [`crate::uow::Tx::outbox`].
//!
//! A use case that changes the graph (a grant, a revocation, a node's `parent`) enqueues the
//! batch in the same transaction as its domain rows and event. After the commit the request
//! path delivers the entry with a 2 s timeout: on success it marks it delivered; on failure a
//! compensating transaction removes the domain rows and cancels the entry, and the request
//! answers 503. Entries left `pending` by a crash are delivered by the relay singleton, oldest
//! first.

use async_trait::async_trait;
use rustdrive_domain::{RelationshipBatch, TenantId, Timestamp};

use crate::error::AppError;

/// Position of an entry in the outbox; delivery follows this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OutboxId(pub i64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OutboxState {
    Pending,
    Delivered,
    /// Compensated: the domain change was rolled back and the batch must never be sent.
    Cancelled,
}

impl OutboxState {
    pub fn as_str(self) -> &'static str {
        match self {
            OutboxState::Pending => "pending",
            OutboxState::Delivered => "delivered",
            OutboxState::Cancelled => "cancelled",
        }
    }
}

/// One entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxEntry {
    pub id: OutboxId,
    pub tenant: TenantId,
    pub batch: RelationshipBatch,
    pub state: OutboxState,
    pub attempts: u32,
    pub last_error: Option<String>,
    pub created_at: Timestamp,
}

#[async_trait]
pub trait RelationshipOutbox: Send {
    /// Adds a pending entry; it becomes visible to the relay when the transaction commits.
    async fn enqueue(&mut self, batch: &RelationshipBatch) -> Result<OutboxId, AppError>;

    /// The entry, if it exists in `tenant`.
    async fn get(
        &mut self,
        tenant: TenantId,
        id: OutboxId,
    ) -> Result<Option<OutboxEntry>, AppError>;

    /// Pending → delivered. Returns whether the entry was pending.
    async fn mark_delivered(&mut self, tenant: TenantId, id: OutboxId) -> Result<bool, AppError>;

    /// Pending → cancelled (compensation). Returns whether the entry was pending.
    async fn cancel(&mut self, tenant: TenantId, id: OutboxId) -> Result<bool, AppError>;

    /// Counts a failed attempt and keeps the entry pending.
    async fn record_failure(
        &mut self,
        tenant: TenantId,
        id: OutboxId,
        error: &str,
    ) -> Result<(), AppError>;

    /// The relay's work list across tenants: up to `limit` pending entries, oldest first,
    /// locked so that two relays never take the same entry.
    async fn claim_pending(&mut self, limit: u32) -> Result<Vec<OutboxEntry>, AppError>;
}
