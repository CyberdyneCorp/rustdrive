//! Tenant moves: the fenced move (phase 8, decisions T16–T18) and the online move (phase 9,
//! L1–L17, [`online`]): the operator's commands and the state machine that drives a move from
//! `planned` to `done`.
//!
//! ```text
//! planned → preparing → fencing → draining → copying → verifying → cutting_over
//!    │          │          │          │          │          │           │
//!    └──────────┴──────────┴─ abort ──┴──────────┴──────────┘           ▼
//!                        (source active again,              cleanup_pending → done
//!                         destination emptied)
//! ```
//!
//! - [`TenantMoves`]: start (`rustdrive admin tenant move`), status and abort requests.
//! - [`Mover`] (`machine`): claims a move's lease and runs its steps; the `tenants.mover`
//!   catalog singleton ([`MoverTask`]) and the CLI both use it. A step re-checks the lease
//!   before every write and records its completion only while it holds the lease, so a node
//!   that stops is replaced by another that repeats the unrecorded step (every step is
//!   idempotent).
//! - `estimate`: the checks of `planned` and the fenced-time estimate.
//! - `fence`: `preparing` and `fencing`, and the fenced-time budget.
//! - `drain`: `draining`.
//! - `cutover`: `cutting_over` and `cleanup_pending`.
//! - `abort`: what an abort undoes.
//!
//! The rows move through [`TenantMover`] (W2-MOVE-COPY) or, online, through
//! [`TenantReplicator`]; the catalog through [`MoveStore`]; residency, the fence and the drain
//! checks through [`ShardMoveControl`].

mod abort;
mod cutover;
mod drain;
mod estimate;
mod fence;
mod machine;
// Phase 9: the online move's steps (L7).
pub mod online;
#[cfg(test)]
mod tests;

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use rustdrive_domain::OrgId;
use rustdrive_domain::shard::{MoveModeRequest, PlacementState, ShardId, VerifyMode};
use uuid::Uuid;

use crate::error::AppError;
use crate::ports::move_verifier::MoveVerifier;
use crate::ports::shard_move_control::ShardMoveControl;
use crate::ports::tenant_directory::TenantDirectory;
use crate::ports::tenant_mover::TenantMover;
use crate::ports::tenant_moves::{MoveId, MoveStore, NewMove, TenantMove};
use crate::ports::tenant_replicator::TenantReplicator;
use crate::ports::{Clock, IdGen};

pub use estimate::ROWS_PER_SECOND;
pub use machine::{
    FENCE_ATTEMPTS, FENCED_BUCKETS, FENCED_SECONDS, MOVES, Mover, MoverTask, Progress,
    STEP_BUCKETS, STEP_SECONDS,
};
pub use online::{OnlineSettings, POST_VERIFY, ReplicationCounts, UnwiredReplicator, source_held};

/// How a move runs (`move.*`, T15).
#[derive(Debug, Clone, PartialEq)]
pub struct MoveSettings {
    /// The longest a move may keep the tenant's writes fenced unless forced
    /// (`move.max_fenced_seconds`): a larger estimate is refused, and a move still fenced
    /// after it aborts before cut-over.
    pub max_fenced: Duration,
    /// How long `draining` waits (`move.drain_timeout_seconds`).
    pub drain_timeout: Duration,
    /// How long the source keeps the tenant's rows after cut-over
    /// (`move.source_retention_hours`).
    pub source_retention: Duration,
    /// Rows per purge call when an abort empties the destination (`move.copy_batch_rows`).
    pub batch_rows: u32,
    /// How long a claimed move stays leased without a renewal.
    pub lease: Duration,
    /// How long the fence waits for the tenant's in-flight transactions, per attempt.
    pub fence_lock_timeout: Duration,
    pub fence_attempts: u32,
    /// The pause between two drain checks.
    pub poll: Duration,
    /// How long a move whose step failed (a cut-over or an abort that keeps failing, say on
    /// an unreachable shard) waits before it is claimable again.
    pub retry_after: Duration,
    /// The online move (`move.online.*`).
    pub online: OnlineSettings,
}

impl Default for MoveSettings {
    fn default() -> Self {
        Self {
            max_fenced: Duration::from_secs(300),
            drain_timeout: Duration::from_secs(120),
            source_retention: Duration::from_hours(24),
            batch_rows: 10_000,
            lease: Duration::from_secs(60),
            fence_lock_timeout: Duration::from_secs(10),
            fence_attempts: 3,
            poll: Duration::from_secs(1),
            retry_after: Duration::from_secs(30),
            online: OnlineSettings::default(),
        }
    }
}

/// Everything a move talks to.
#[derive(Clone)]
pub struct MoveDeps {
    pub directory: Arc<dyn TenantDirectory>,
    pub store: Arc<dyn MoveStore>,
    pub control: Arc<dyn ShardMoveControl>,
    pub mover: Arc<dyn TenantMover>,
    /// The online move's replication (phase 9).
    pub replicator: Arc<dyn TenantReplicator>,
    /// The online move's verification passes (phase 9, L15).
    pub verifier: Arc<dyn MoveVerifier>,
    pub clock: Arc<dyn Clock>,
    pub ids: Arc<dyn IdGen>,
}

impl fmt::Debug for MoveDeps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MoveDeps").finish_non_exhaustive()
    }
}

/// What an operator asks of a move (`rustdrive admin tenant move`, L13).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MoveRequest {
    pub mode: MoveModeRequest,
    /// `None`: an online move verifies in full when the full checksum fits under a second,
    /// incrementally otherwise (L15).
    pub verify: Option<VerifyMode>,
    /// The fenced-time budget does not apply.
    pub force: bool,
}

impl MoveRequest {
    /// A fenced move (phase 8).
    pub fn fenced(force: bool) -> Self {
        Self {
            mode: MoveModeRequest::Fenced,
            verify: None,
            force,
        }
    }
}

/// The operator's commands (T20): only `rustdrive admin tenant move|move-status|move-abort`
/// reach them; no tenant-facing interface does.
#[derive(Debug, Clone)]
pub struct TenantMoves {
    deps: MoveDeps,
    settings: MoveSettings,
}

impl TenantMoves {
    pub fn new(deps: MoveDeps, settings: MoveSettings) -> Self {
        Self { deps, settings }
    }

    pub fn settings(&self) -> &MoveSettings {
        &self.settings
    }

    /// Starts a fenced move of `org`'s tenant to `to` ([`Self::start_with`]).
    pub async fn start(
        &self,
        org: &OrgId,
        to: &ShardId,
        force: bool,
        started_by: &str,
    ) -> Result<TenantMove, AppError> {
        self.start_with(org, to, &MoveRequest::fenced(force), started_by)
            .await
    }

    /// Starts moving `org`'s tenant to `to`: runs the checks of `planned` (both shards active,
    /// equal migrations, the tenant active on its shard, and for a fenced move the estimate
    /// within `move.max_fenced_seconds` unless `force`), resolves the mode (an `online` move
    /// needs every prerequisite of the probe; `auto` runs online when they hold, else fenced,
    /// L13) and records the move. Nothing is fenced yet; a [`Mover`] runs it. 404 for an
    /// unknown organization, 409 when a check fails (naming each missing prerequisite) or the
    /// tenant has an unfinished move; 503 when the probe cannot reach a shard.
    pub async fn start_with(
        &self,
        org: &OrgId,
        to: &ShardId,
        request: &MoveRequest,
        started_by: &str,
    ) -> Result<TenantMove, AppError> {
        let placement = self
            .deps
            .directory
            .by_org(org)
            .await?
            .ok_or_else(AppError::not_found)?;
        if placement.state != PlacementState::Active {
            return Err(AppError::conflict(format!(
                "the tenant's placement is {}, not active",
                placement.state
            )));
        }
        let previous = self.deps.store.latest(placement.tenant).await?;
        if let Some(held) = previous.filter(source_held) {
            return Err(AppError::conflict(format!(
                "the tenant's move {} keeps its rows on {} after verification found tables \
                 that differ; release them with `rustdrive admin tenant move-release-source` \
                 first",
                held.id, held.from
            )));
        }
        let plan = estimate::Plan {
            tenant: placement.tenant,
            from: &placement.shard,
            to,
            epoch: placement.epoch,
            force: request.force,
        };
        let chosen = online::choose(&self.deps, &self.settings, &plan, request).await?;
        let new = NewMove {
            id: MoveId(self.deps.ids.next()),
            tenant: placement.tenant,
            from: placement.shard.clone(),
            to: to.clone(),
            from_epoch: placement.epoch,
            mode: chosen.mode,
            verify_mode: chosen.verify_mode,
            force: request.force,
            estimate_seconds: chosen.estimate.seconds,
            started_by: started_by.to_owned(),
        };
        self.deps.store.create(&new).await
    }

    /// `org`'s newest move, finished or not.
    pub async fn status(&self, org: &OrgId) -> Result<Option<TenantMove>, AppError> {
        let Some(placement) = self.deps.directory.by_org(org).await? else {
            return Ok(None);
        };
        self.deps.store.latest(placement.tenant).await
    }

    /// Move `id` as the catalog holds it.
    pub async fn get(&self, id: MoveId) -> Result<Option<TenantMove>, AppError> {
        self.deps.store.get(id).await
    }

    /// Asks `org`'s unfinished move to abort; a [`Mover`] carries the abort out. 404 without
    /// an unfinished move, 409 once it is cutting over.
    pub async fn abort(&self, org: &OrgId, by: &str) -> Result<TenantMove, AppError> {
        let current = self
            .status(org)
            .await?
            .filter(|m| !m.step.is_finished())
            .ok_or_else(AppError::not_found)?;
        let reason = format!("aborted by {by}");
        self.deps
            .store
            .request_abort(current.id, &reason, None)
            .await
    }

    /// Releases the source rows `org`'s last move holds after verification pass 3 found
    /// tables that differ (L15), once an operator repaired the destination: the move finishes
    /// at its next run and `tenants.departed_purge` may purge the source after the retention.
    /// 404 without a move, 409 when it holds nothing.
    pub async fn release_source(&self, org: &OrgId, by: &str) -> Result<TenantMove, AppError> {
        let current = self.status(org).await?.ok_or_else(AppError::not_found)?;
        if !source_held(&current) {
            return Err(AppError::conflict(
                "the tenant's last move holds no source rows",
            ));
        }
        self.deps
            .store
            .release_source(current.id, by)
            .await?
            .ok_or_else(|| AppError::conflict("the move changed meanwhile; try again"))
    }

    /// A runner of moves that leases them as `owner` (unique per process).
    pub fn mover(&self, owner: impl Into<String>) -> Mover {
        Mover::new(self.deps.clone(), self.settings.clone(), owner.into())
    }

    /// A unique lease owner for this process: `prefix`, the process ID and a random suffix.
    pub fn owner_id(prefix: &str) -> String {
        // A UUIDv7's tail is random.
        let suffix = Uuid::now_v7().simple().to_string();
        format!("{prefix}:{}:{}", std::process::id(), &suffix[24..])
    }
}
