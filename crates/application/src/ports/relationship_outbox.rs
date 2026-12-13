//! Relationship writes waiting for delivery to the `ReBAC` graph (`relationship_outbox`,
//! design D-2.4, decisions B3 and B4). Reached through [`crate::uow::Tx::outbox`].
//!
//! A use case that changes the graph (a grant, a revocation, a node's `parent`) enqueues the
//! batch in the same transaction as its domain rows and event. Delivery follows three rules:
//!
//! 1. **One deliverer per entry.** Whoever delivers an entry first takes a time-limited lease
//!    on it ([`RelationshipOutbox::claim`] on the request path,
//!    [`RelationshipOutbox::claim_pending`] in the relay) and finishes it with the returned
//!    [`OutboxClaim`]. A finish whose lease was lost changes nothing.
//! 2. **Commit order per object.** An entry is claimable only while no older pending entry of
//!    its tenant changes one of its objects. So a later revocation is never overtaken by an
//!    earlier grant, and a grant is never re-sent after a revocation that followed it.
//! 3. **The relay waits for the request path.** It takes an unleased entry only once it is
//!    older than the request path's delivery window (`authz.pyloros.write_timeout_ms`), and a
//!    leased one only once the lease has expired.
//!
//! After the commit the request path claims its entry and delivers it with a 2 s timeout. On
//! success it marks the entry delivered. On failure a compensating transaction restores the
//! domain rows and cancels the entry, and the request answers 503. When the outcome is unknown
//! (a timeout or a 5xx: the write may have landed) the compensating transaction also enqueues
//! [`RelationshipBatch::inverse`], which the request path delivers like any entry, the relay
//! retrying it if needed. If the claim is refused because an older change to the same object
//! is still pending, the request path leaves the entry to the relay, which delivers both in
//! order; a change that must be in force on return (sharing) waits for it instead, within the
//! claim lease, and is compensated past that.
//!
//! A batch the graph rejects is never sent again: it becomes `failed`, leaves the pending set
//! and so stops holding back later changes to its objects. Delivered and cancelled entries
//! are pruned by age.

use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{ObjectRef, RelationshipBatch, TenantId, Timestamp};
use uuid::Uuid;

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
    /// Dead: the graph rejected the batch, or it no longer decodes. It no longer holds back
    /// later changes to its objects; an operator decides what to do with it.
    Failed,
}

impl OutboxState {
    pub fn as_str(self) -> &'static str {
        match self {
            OutboxState::Pending => "pending",
            OutboxState::Delivered => "delivered",
            OutboxState::Cancelled => "cancelled",
            OutboxState::Failed => "failed",
        }
    }
}

/// Identifies one lease; a newer claim of the same entry gets a different token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LeaseToken(pub Uuid);

/// Who may deliver a pending entry, and until when.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Lease {
    pub token: LeaseToken,
    pub until: Timestamp,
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
    /// Set while a deliverer holds the entry.
    pub lease: Option<Lease>,
    /// After a failed attempt: the relay leaves the entry alone until then.
    pub retry_at: Option<Timestamp>,
}

/// A claimed entry: the right to deliver it and then finish it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxClaim {
    pub entry: OutboxEntry,
    pub token: LeaseToken,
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

    /// The pending entries of `tenant` that change `object`, oldest first: what has yet to
    /// reach the graph before its decisions on `object` follow the committed rows.
    async fn pending_for(
        &mut self,
        tenant: TenantId,
        object: ObjectRef,
    ) -> Result<Vec<OutboxId>, AppError>;

    /// The request path's claim on the entry it just committed, leased for `lease_for`.
    /// `None` unless the entry is pending, unleased (or its lease expired), and no older
    /// pending entry of the tenant changes one of its objects.
    async fn claim(
        &mut self,
        tenant: TenantId,
        id: OutboxId,
        lease_for: Duration,
    ) -> Result<Option<OutboxClaim>, AppError>;

    /// The relay's work list across tenants, oldest first, up to `limit` entries, each leased
    /// for `lease_for`. Takes an unleased entry only once it is older than `older_than` and
    /// past its `retry_at`, a leased one only once its lease has expired, and never an entry
    /// behind an older pending entry of its tenant that changes a common object and is not in
    /// the same list. A pending entry that no longer decodes is marked failed instead of
    /// failing the call. The relay delivers the list in order and, at the first failure,
    /// releases the claims of later entries that change one of its objects.
    async fn claim_pending(
        &mut self,
        older_than: Duration,
        lease_for: Duration,
        limit: u32,
    ) -> Result<Vec<OutboxClaim>, AppError>;

    /// Pending → delivered. `false` if the lease was lost or the entry is no longer pending.
    async fn mark_delivered(&mut self, claim: &OutboxClaim) -> Result<bool, AppError>;

    /// Pending → cancelled (compensation). `false` like [`Self::mark_delivered`].
    async fn cancel(&mut self, claim: &OutboxClaim) -> Result<bool, AppError>;

    /// Counts a failed attempt, keeps the entry pending, releases the lease and leaves the
    /// entry to the relay no sooner than `retry_after` from now.
    async fn record_failure(
        &mut self,
        claim: &OutboxClaim,
        error: &str,
        retry_after: Duration,
    ) -> Result<bool, AppError>;

    /// Pending → failed, counting the attempt. `false` like [`Self::mark_delivered`].
    async fn mark_failed(&mut self, claim: &OutboxClaim, error: &str) -> Result<bool, AppError>;

    /// Releases the lease without counting an attempt (the relay skipping entries behind a
    /// failure).
    async fn release(&mut self, claim: &OutboxClaim) -> Result<bool, AppError>;

    /// Deletes up to `limit` delivered or cancelled entries created more than `older_than`
    /// ago, across tenants (the prune singleton). Pending and failed entries stay. Returns how
    /// many were deleted.
    async fn prune(&mut self, older_than: Duration, limit: u32) -> Result<u64, AppError>;
}
