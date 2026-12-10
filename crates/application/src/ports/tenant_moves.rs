//! The catalog's record of tenant moves (phase 8, decision T16): one row per move in
//! `tenant_moves`, driven step by step by the `tenants.mover` catalog singleton or an operator's
//! `rustdrive admin tenant move`. A service port, outside any shard transaction.
//!
//! A node works on a move only while it holds the move's lease: [`MoveStore::claim`] takes it,
//! [`MoveStore::renew`] extends it before every write, and [`MoveStore::advance`] records a
//! finished step only for the lease holder and only from the step it read, so a node whose
//! lease ran out can never record anything. A dead node's lease expires and another node
//! resumes the move from its last recorded step; every step is idempotent, so repeating a step
//! whose effects were written but not recorded is safe.
//!
//! The placement writes of a move ([`MoveStore::set_placement`]) live here too: the catalog is
//! one database, and [`TenantDirectory`](super::tenant_directory::TenantDirectory) only reads
//! placements.

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::shard::{PlacementEpoch, PlacementState, ShardId};
use rustdrive_domain::{TenantId, Timestamp};
use serde_json::Value;
use uuid::Uuid;

use crate::error::AppError;

/// A move's ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MoveId(pub Uuid);

impl fmt::Display for MoveId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// The steps of a fenced move, in order (T16). `Done` and `Aborted` are final.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MoveStep {
    Planned,
    Preparing,
    Fencing,
    Draining,
    Copying,
    Verifying,
    CuttingOver,
    CleanupPending,
    Done,
    Aborted,
}

impl MoveStep {
    pub const ALL: [MoveStep; 10] = [
        Self::Planned,
        Self::Preparing,
        Self::Fencing,
        Self::Draining,
        Self::Copying,
        Self::Verifying,
        Self::CuttingOver,
        Self::CleanupPending,
        Self::Done,
        Self::Aborted,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Planned => "planned",
            Self::Preparing => "preparing",
            Self::Fencing => "fencing",
            Self::Draining => "draining",
            Self::Copying => "copying",
            Self::Verifying => "verifying",
            Self::CuttingOver => "cutting_over",
            Self::CleanupPending => "cleanup_pending",
            Self::Done => "done",
            Self::Aborted => "aborted",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == value)
    }

    /// `Done` or `Aborted`.
    pub fn is_finished(self) -> bool {
        matches!(self, Self::Done | Self::Aborted)
    }

    /// Before `CuttingOver`: the move can still abort and leave the tenant on its source.
    pub fn can_abort(self) -> bool {
        self < Self::CuttingOver
    }
}

impl fmt::Display for MoveStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One move as the catalog records it.
#[derive(Debug, Clone, PartialEq)]
pub struct TenantMove {
    pub id: MoveId,
    pub tenant: TenantId,
    pub from: ShardId,
    pub to: ShardId,
    /// The placement epoch on the source; the destination holds the tenant at the next one.
    pub from_epoch: PlacementEpoch,
    pub step: MoveStep,
    /// Started with `--force`: the fenced-time budget does not apply.
    pub force: bool,
    pub estimate_seconds: Option<u64>,
    /// When the source was fenced; kept until the move ends.
    pub fenced_at: Option<Timestamp>,
    /// Per-table counts and checksums and the audit heads, from the `verifying` step.
    pub verification: Option<Value>,
    /// Why the move aborted (or is aborting).
    pub error: Option<String>,
    /// An abort was requested (by an operator or a failed step) and runs at the next step.
    pub abort_requested: bool,
    /// The node holding the lease, if any.
    pub lease_owner: Option<String>,
    pub started_by: String,
    pub started_at: Timestamp,
    /// When the current step was entered.
    pub step_started_at: Timestamp,
    /// Not claimable before this time (`cleanup_pending` waits for the retention).
    pub run_after: Option<Timestamp>,
    pub finished_at: Option<Timestamp>,
}

impl TenantMove {
    /// The epoch the destination holds the tenant at.
    pub fn to_epoch(&self) -> PlacementEpoch {
        self.from_epoch.next()
    }
}

/// A move to record in step `planned`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMove {
    pub id: MoveId,
    pub tenant: TenantId,
    pub from: ShardId,
    pub to: ShardId,
    pub from_epoch: PlacementEpoch,
    pub force: bool,
    pub estimate_seconds: u64,
    pub started_by: String,
}

/// What finishing a step records: the next step and what the step learned.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StepChange {
    pub step: Option<MoveStep>,
    /// Set once, by `fencing`; later values are ignored.
    pub fenced_at: Option<Timestamp>,
    pub verification: Option<Value>,
    pub run_after: Option<Timestamp>,
}

impl StepChange {
    pub fn to(step: MoveStep) -> Self {
        Self {
            step: Some(step),
            ..Self::default()
        }
    }
}

#[async_trait]
pub trait MoveStore: Send + Sync + fmt::Debug {
    /// Records a new move in step `planned`. A move of the tenant resting in `cleanup_pending`
    /// is closed as `done` first (its source rows wait for the departed purge either way);
    /// any other unfinished move of the tenant makes this 409 `conflict`.
    async fn create(&self, new: &NewMove) -> Result<TenantMove, AppError>;

    async fn get(&self, id: MoveId) -> Result<Option<TenantMove>, AppError>;

    /// The tenant's newest move, finished or not.
    async fn latest(&self, tenant: TenantId) -> Result<Option<TenantMove>, AppError>;

    /// Takes the lease of move `id` (or of the oldest claimable move when `None`) for `owner`
    /// until `lease` from now. Claimable: unfinished, its lease free, expired or already
    /// `owner`'s, and its `run_after` passed. `None` when nothing is claimable.
    async fn claim(
        &self,
        id: Option<MoveId>,
        owner: &str,
        lease: Duration,
    ) -> Result<Option<TenantMove>, AppError>;

    /// Extends `owner`'s lease on `id`; `false` when `owner` no longer holds it.
    async fn renew(&self, id: MoveId, owner: &str, lease: Duration) -> Result<bool, AppError>;

    /// Records that `owner` finished step `from` of `id`: moves it to `change.step` (finishing
    /// it at `done` or `aborted`) and stores what the change carries. `None`, with nothing
    /// written, unless `owner` holds the lease, the move is still at `from`, and no abort is
    /// pending (a pending abort only lets the move reach `aborted`).
    async fn advance(
        &self,
        id: MoveId,
        owner: &str,
        from: MoveStep,
        change: &StepChange,
    ) -> Result<Option<TenantMove>, AppError>;

    /// Gives up `owner`'s lease on `id` (nothing when it does not hold it).
    async fn release(&self, id: MoveId, owner: &str) -> Result<(), AppError>;

    /// Backs off after a failed step: gives up `owner`'s lease on `id` and makes the move
    /// unclaimable before `until` (or its later `run_after`), so a move whose step keeps
    /// failing does not keep the mover from the others. Nothing when `owner` does not hold it.
    async fn defer(&self, id: MoveId, owner: &str, until: Timestamp) -> Result<(), AppError>;

    /// Asks move `id` to abort with `reason` (the first reason is kept), storing
    /// `verification` when given. 409 `conflict` once the move reached `cutting_over`; the
    /// move as it is when it already aborted or an abort is pending.
    async fn request_abort(
        &self,
        id: MoveId,
        reason: &str,
        verification: Option<&Value>,
    ) -> Result<TenantMove, AppError>;

    /// Unfinished moves by step, for `rustdrive_tenant_moves{state}`.
    async fn unfinished(&self) -> Result<Vec<(MoveStep, u64)>, AppError>;

    /// Points the placement of `m`'s tenant at `shard` with `epoch` and `state`, notifying the
    /// routing caches, in one transaction that also holds `m`'s row: only while `owner` holds
    /// `m`'s lease (`false`, with nothing written, otherwise), and only from the move's source
    /// at `m.from_epoch` (409 `conflict` when the placement is elsewhere; another move has
    /// changed it). Idempotent: `true` when the placement is already there.
    async fn set_placement(
        &self,
        m: &TenantMove,
        owner: &str,
        shard: &ShardId,
        epoch: PlacementEpoch,
        state: PlacementState,
    ) -> Result<bool, AppError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_round_trip_and_order() {
        for step in MoveStep::ALL {
            assert_eq!(MoveStep::parse(step.as_str()), Some(step));
        }
        assert_eq!(MoveStep::parse("gone"), None);
        assert!(MoveStep::Verifying.can_abort());
        assert!(!MoveStep::CuttingOver.can_abort());
        assert!(!MoveStep::CleanupPending.can_abort());
        assert!(MoveStep::Aborted.is_finished() && MoveStep::Done.is_finished());
        assert!(!MoveStep::CleanupPending.is_finished());
    }
}
