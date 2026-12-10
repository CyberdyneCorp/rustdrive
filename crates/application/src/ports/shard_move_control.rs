//! The control plane of a tenant move on the shards (phase 8, decisions T5 and T16): a
//! tenant's residency on each shard, the fence, the drain checks and the cut-over write. A
//! service port, outside any tenant transaction: each call opens its own transaction on the
//! shard it names. The rows themselves move through
//! [`TenantMover`](super::tenant_mover::TenantMover).
//!
//! Every call is idempotent for its arguments, so a mover that resumes a step repeats it
//! safely. Unreachable shards answer 503 `shard_unavailable`; a residency that does not allow
//! the transition answers 409 `conflict` and changes nothing.
//!
//! Every residency write takes the move's [`MoveLease`]: it locks the tenant's residency row,
//! renews the lease while the row is locked, and writes only if the lease is still held. A node
//! whose lease ran out (a stall longer than the lease) therefore writes nothing, and a node
//! that took the move over waits for any write still in flight before its own: residency
//! writes of one tenant are serialized in lease order, so a stale node can never undo a later
//! move's fence or import.

use std::collections::BTreeSet;
use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::TenantId;
use rustdrive_domain::shard::{PlacementEpoch, Residency, ShardId};

use crate::error::AppError;
use crate::ports::audit_log::ChainHead;

/// What still runs for a fenced tenant on its source shard (T16 `draining`). The copy may
/// start once every count is zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DrainStatus {
    /// Jobs of the tenant in state `running`.
    pub running_jobs: u64,
    /// Audited events of the tenant the audit writer has not chained yet.
    pub unchained_events: u64,
    /// Relationship outbox entries of the tenant not delivered to the graph yet. Counted only
    /// when a relay delivers them; without one (`authz.backend = "postgres"`) the control
    /// reports 0 and the copy carries them to the destination.
    pub pending_outbox: u64,
    /// Events of a tenant with active webhook subscriptions that the dispatcher has not
    /// passed yet.
    pub undispatched_events: u64,
}

impl DrainStatus {
    pub fn is_drained(&self) -> bool {
        *self == Self::default()
    }
}

impl fmt::Display for DrainStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} running jobs, {} unchained audit events, {} pending outbox entries, \
             {} undispatched webhook events",
            self.running_jobs, self.unchained_events, self.pending_outbox, self.undispatched_events
        )
    }
}

/// The `tenant.moved` event cut-over appends on the destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedFacts {
    pub from: ShardId,
    pub to: ShardId,
    /// The tenant's new placement epoch.
    pub epoch: PlacementEpoch,
}

/// The lease of the move a residency write belongs to.
#[async_trait]
pub trait MoveLease: Send + Sync {
    /// Renews the lease; `false` when the caller no longer holds it. A write whose renewal
    /// answers `false` changes nothing and fails (409 `conflict`).
    async fn renew(&self) -> Result<bool, AppError>;
}

/// The error of a residency write refused because the move's lease was lost.
pub fn lease_lost() -> AppError {
    AppError::conflict("the move's lease was lost: another node runs it now")
}

#[async_trait]
pub trait ShardMoveControl: Send + Sync + fmt::Debug {
    /// The shard's applied migration versions: a move needs equal sets on both shards, or the
    /// binary copy would map columns wrongly.
    async fn migrations(&self, shard: &ShardId) -> Result<BTreeSet<i64>, AppError>;

    /// The tenant's residency on `shard`, with its epoch.
    async fn residency(
        &self,
        shard: &ShardId,
        tenant: TenantId,
    ) -> Result<Option<(Residency, PlacementEpoch)>, AppError>;

    /// Destination `importing` at `epoch` (T16 `preparing`): nothing else may read or write
    /// the tenant there while rows arrive. 409 when the tenant is `active` or `fenced` there.
    async fn begin_import(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        epoch: PlacementEpoch,
        lease: &dyn MoveLease,
    ) -> Result<(), AppError>;

    /// Source `fenced` (T5): takes the tenant's gate lock exclusively, waiting at most
    /// `lock_timeout` for its in-flight transactions, flips the residency and releases the
    /// lock. `false` when the lock was not granted in time (nothing changed). `true` when the
    /// tenant is fenced, also when it already was. 409 unless it is `active` or `fenced` at
    /// `epoch`.
    async fn fence(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        epoch: PlacementEpoch,
        lock_timeout: Duration,
        lease: &dyn MoveLease,
    ) -> Result<bool, AppError>;

    /// Source back to `active` at `epoch` after an abort; nothing when it is `active` there
    /// already. 409 unless it is `fenced` or `active` at `epoch`.
    async fn unfence(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        epoch: PlacementEpoch,
        lease: &dyn MoveLease,
    ) -> Result<(), AppError>;

    /// What still runs for the tenant on `shard`.
    async fn drain_status(
        &self,
        shard: &ShardId,
        tenant: TenantId,
    ) -> Result<DrainStatus, AppError>;

    /// The tenant's rows in `tables` on `shard`, for the fenced-time estimate.
    async fn row_count(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        tables: &[String],
    ) -> Result<u64, AppError>;

    /// The last entry of the tenant's audit chain on `shard`.
    async fn audit_head(
        &self,
        shard: &ShardId,
        tenant: TenantId,
    ) -> Result<Option<ChainHead>, AppError>;

    /// Cut-over on the destination: `importing` at `facts.epoch` becomes `active`, and an
    /// audited `tenant.moved` event is appended, in one transaction. Nothing when the tenant
    /// is `active` there at that epoch already (the event was written then); 409 otherwise.
    async fn activate(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        facts: &MovedFacts,
        lease: &dyn MoveLease,
    ) -> Result<(), AppError>;

    /// Cut-over on the source: `fenced` at `epoch` becomes `departed`; nothing when it is
    /// `departed` at `epoch` already; 409 otherwise (a source that is not fenced must not lose
    /// the tenant).
    async fn depart(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        epoch: PlacementEpoch,
        lease: &dyn MoveLease,
    ) -> Result<(), AppError>;

    /// Pauses (`true`) or resumes job claims of the tenant on `shard`
    /// (`tenant_residency.claims_paused_at`, L16): an online move's `quiescing` pauses them so
    /// the drain under the fence finds no long job running; cut-over, an unfence and an abort
    /// resume them. Reads, writes and enqueues continue. Idempotent; nothing when the shard
    /// holds no residency of the tenant.
    async fn pause_claims(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        paused: bool,
    ) -> Result<(), AppError>;

    /// Abort on the destination: an import at `epoch` becomes `departed`, so the purge may
    /// delete what was copied. `true` when the tenant is departed there at `epoch` (now or
    /// already); `false` when this import never started (nothing to purge).
    async fn discard_import(
        &self,
        shard: &ShardId,
        tenant: TenantId,
        epoch: PlacementEpoch,
        lease: &dyn MoveLease,
    ) -> Result<bool, AppError>;
}
