//! The move state machine (T16): [`Mover`] claims a move's lease and runs its steps until the
//! move rests (`cleanup_pending` before the retention), finishes, or the lease is lost.
//!
//! One step at a time: the step's function does its idempotent writes, each holding the lease
//! (the catalog's placement writes check it in their own transaction, the shards' residency
//! writes renew it while the residency row is locked, the copy renews it first), and the step
//! is recorded only while this node still holds the lease and the move is still at that step.
//! While a step runs, the lease is renewed every third of its length; a renewal that finds the
//! lease gone cancels the step. A node that dies leaves its step
//! unrecorded; after the lease expires, another node claims the move and repeats that step.
//!
//! An online move (phase 9, L7) runs its own steps ([`super::online`]) on the same lease,
//! recording and abort rules; its long waits (the initial sync, the lag threshold, the
//! concurrency limits) defer the move instead of holding the mover, so the `tenants.mover`
//! singleton goes on with other moves meanwhile.
//!
//! Any failure before `cutting_over` aborts the move (its reason is recorded first, so the
//! abort survives a crash too). From `cutting_over` on, and while an abort itself fails,
//! failures are returned and the step is retried: cut-over and abort are idempotent end to end.
//! A move whose step failed is backed off (its lease released, not claimable for
//! `retry_after`), so the `tenants.mover` singleton goes on with the other moves.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures::future::{self, Either};
use rustdrive_domain::Timestamp;
use rustdrive_domain::shard::{PlacementEpoch, PlacementState, ShardId};
use serde_json::{Value, json};

use super::{MoveDeps, MoveSettings, abort, cutover, drain, estimate, fence, online};
use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::shard_move_control::MoveLease;
use crate::ports::singleton_lock::SingletonGuard;
use crate::ports::tenant_moves::{MoveId, MoveMode, MoveStep, StepChange, TenantMove};

/// `rustdrive_tenant_moves{state}`: unfinished moves by step.
pub const MOVES: &str = "rustdrive_tenant_moves";
/// `rustdrive_tenant_move_step_seconds{step, mode}`: how long each finished step took.
pub const STEP_SECONDS: &str = "rustdrive_tenant_move_step_seconds";
/// `rustdrive_tenant_fenced_seconds{mode}`: from the fence to cut-over, an unfence or abort.
pub const FENCED_SECONDS: &str = "rustdrive_tenant_fenced_seconds";
/// `rustdrive_tenant_move_fence_attempts_total{result}`: how online fences ended (L18).
pub const FENCE_ATTEMPTS: &str = "rustdrive_tenant_move_fence_attempts_total";
/// Buckets of [`STEP_SECONDS`] (the contract's).
pub const STEP_BUCKETS: &[f64] = &[
    1.0, 5.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0, 3600.0,
];
/// Buckets of [`FENCED_SECONDS`] (the contract's; below 1 s for online fences, L18).
pub const FENCED_BUCKETS: &[f64] = &[
    0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0,
];

/// What a step function decided.
#[derive(Debug)]
pub(super) enum Outcome {
    /// Record the step as finished with this change.
    To(StepChange),
    /// Not finished: run the step again after this pause.
    Wait(Duration),
    /// Nothing to do before `run_after`.
    Rest,
    /// Not finished, and nothing to do for a while: release the move and leave it unclaimable
    /// for this long (an online move waiting on replication, L7).
    Defer(Duration),
    /// Abort the move with this reason (and the verification report that failed).
    Abort {
        reason: String,
        verification: Option<Value>,
    },
}

impl Outcome {
    pub(super) fn abort(reason: String) -> Self {
        Self::Abort {
            reason,
            verification: None,
        }
    }
}

/// Why a step function stopped.
#[derive(Debug)]
pub(super) enum StepError {
    /// This node no longer holds the move's lease: it must write nothing more.
    LeaseLost,
    Failed(AppError),
}

impl From<AppError> for StepError {
    fn from(err: AppError) -> Self {
        Self::Failed(err)
    }
}

/// What the step functions share.
pub(super) struct Ctx<'a> {
    pub deps: &'a MoveDeps,
    pub settings: &'a MoveSettings,
    pub owner: &'a str,
}

impl Ctx<'_> {
    /// Renews the lease before a write; [`StepError::LeaseLost`] when it is gone.
    pub async fn hold(&self, m: &TenantMove) -> Result<(), StepError> {
        let lease = self.settings.lease;
        if self.deps.store.renew(m.id, self.owner, lease).await? {
            Ok(())
        } else {
            Err(StepError::LeaseLost)
        }
    }

    pub fn now(&self) -> Timestamp {
        self.deps.clock.now()
    }

    /// The lease of `m` for one residency write; pass its outcome through [`Lease::check`].
    pub fn lease<'m>(&'m self, m: &'m TenantMove) -> Lease<'m> {
        Lease {
            ctx: self,
            m,
            lost: AtomicBool::new(false),
        }
    }

    /// Points `m`'s placement at `shard` while this node holds `m`'s lease.
    pub async fn set_placement(
        &self,
        m: &TenantMove,
        shard: &ShardId,
        epoch: PlacementEpoch,
        state: PlacementState,
    ) -> Result<(), StepError> {
        let store = &self.deps.store;
        if store
            .set_placement(m, self.owner, shard, epoch, state)
            .await?
        {
            Ok(())
        } else {
            Err(StepError::LeaseLost)
        }
    }
}

/// [`MoveLease`] for one residency write of a step: remembers a lost lease, so the write's
/// error becomes [`StepError::LeaseLost`].
pub(super) struct Lease<'a> {
    ctx: &'a Ctx<'a>,
    m: &'a TenantMove,
    lost: AtomicBool,
}

impl Lease<'_> {
    /// The write's outcome as a step's: [`StepError::LeaseLost`] when the lease was gone.
    pub fn check<T>(&self, result: Result<T, AppError>) -> Result<T, StepError> {
        if self.lost.load(Ordering::Acquire) {
            return Err(StepError::LeaseLost);
        }
        result.map_err(StepError::Failed)
    }
}

#[async_trait]
impl MoveLease for Lease<'_> {
    async fn renew(&self) -> Result<bool, AppError> {
        let (ctx, m) = (self.ctx, self.m);
        let held = ctx
            .deps
            .store
            .renew(m.id, ctx.owner, ctx.settings.lease)
            .await?;
        if !held {
            self.lost.store(true, Ordering::Release);
        }
        Ok(held)
    }
}

/// What one [`Mover::step`] left.
#[derive(Debug, Clone, PartialEq)]
pub enum Progress {
    /// The move changed (a step was recorded, or an abort requested); run the next step.
    Continue(TenantMove),
    /// The step is not finished; run it again after the pause.
    Wait(Duration),
    /// The move is finished or rests until its `run_after`.
    Rest(TenantMove),
    /// Another node holds the move now.
    LeaseLost,
}

/// Runs moves under a lease held as `owner`.
pub struct Mover {
    deps: MoveDeps,
    settings: MoveSettings,
    owner: String,
}

impl fmt::Debug for Mover {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mover")
            .field("owner", &self.owner)
            .finish_non_exhaustive()
    }
}

impl Mover {
    pub(super) fn new(deps: MoveDeps, settings: MoveSettings, owner: String) -> Self {
        Self {
            deps,
            settings,
            owner,
        }
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }

    /// Takes the lease of move `id`, or of the oldest claimable move.
    pub async fn claim(&self, id: Option<MoveId>) -> Result<Option<TenantMove>, AppError> {
        self.deps
            .store
            .claim(id, &self.owner, self.settings.lease)
            .await
    }

    /// Claims move `id` (or any claimable move) and runs it until it rests or finishes;
    /// returns it then. `None` when nothing was claimable or the lease was lost on the way.
    /// A step's error is returned after the move is backed off: its lease released, and not
    /// claimable for `retry_after`.
    pub async fn drive(&self, id: Option<MoveId>) -> Result<Option<TenantMove>, AppError> {
        let Some(claimed) = self.claim(id).await? else {
            return Ok(None);
        };
        match self.run(&claimed).await {
            Err(err) => {
                self.back_off(&claimed, &err).await?;
                Err(err)
            }
            done => done,
        }
    }

    /// Runs the move this node has claimed until it rests or finishes; `None` when the lease
    /// was lost.
    async fn run(&self, claimed: &TenantMove) -> Result<Option<TenantMove>, AppError> {
        let mut current = claimed.clone();
        loop {
            match self.step(&current).await? {
                Progress::Continue(next) => current = next,
                Progress::Wait(pause) => {
                    tokio::time::sleep(pause).await;
                    let Some(reread) = self.reread(&current).await? else {
                        return Ok(None);
                    };
                    current = reread;
                }
                Progress::Rest(rested) => {
                    self.deps.store.release(rested.id, &self.owner).await?;
                    return Ok(Some(rested));
                }
                Progress::LeaseLost => return Ok(None),
            }
        }
    }

    /// After a step of `m` failed with `err`: releases the lease and leaves the move
    /// unclaimable for `retry_after`, so other moves run meanwhile.
    async fn back_off(&self, m: &TenantMove, err: &AppError) -> Result<(), AppError> {
        let retry = self.settings.retry_after;
        tracing::warn!(
            move_id = %m.id, tenant = %m.tenant, error = %err,
            retry_after_seconds = retry.as_secs(), "tenant move step failed; retrying later"
        );
        let until = self.deps.clock.now() + retry;
        self.deps.store.defer(m.id, &self.owner, until).await
    }

    /// Runs one step of `m`, which this node has claimed.
    pub async fn step(&self, m: &TenantMove) -> Result<Progress, AppError> {
        if m.step.is_finished() {
            return Ok(Progress::Rest(m.clone()));
        }
        let ctx = Ctx {
            deps: &self.deps,
            settings: &self.settings,
            owner: &self.owner,
        };
        let outcome = self.with_lease(m, run_step(&ctx, m)).await;
        self.settle(m, outcome).await
    }

    /// Runs `work`, renewing the lease meanwhile; [`StepError::LeaseLost`] (and `work`
    /// dropped) as soon as a renewal finds the lease gone.
    async fn with_lease<T>(
        &self,
        m: &TenantMove,
        work: impl Future<Output = Result<T, StepError>>,
    ) -> Result<T, StepError> {
        let renewals = async {
            loop {
                tokio::time::sleep(self.settings.lease / 3).await;
                let renewed = self
                    .deps
                    .store
                    .renew(m.id, &self.owner, self.settings.lease);
                // A catalog error is not a lost lease: the next write's `hold` decides.
                if let Ok(false) = renewed.await {
                    return;
                }
            }
        };
        let (work, renewals) = (std::pin::pin!(work), std::pin::pin!(renewals));
        match future::select(work, renewals).await {
            Either::Left((result, _)) => result,
            Either::Right(((), _)) => Err(StepError::LeaseLost),
        }
    }

    /// Turns a step's outcome into a recorded change.
    async fn settle(
        &self,
        m: &TenantMove,
        outcome: Result<Outcome, StepError>,
    ) -> Result<Progress, AppError> {
        match outcome {
            Ok(Outcome::To(change)) => self.record(m, &change).await,
            Ok(Outcome::Wait(pause)) => Ok(Progress::Wait(pause)),
            Ok(Outcome::Rest) => Ok(Progress::Rest(m.clone())),
            Ok(Outcome::Defer(pause)) => self.defer(m, pause).await,
            Ok(Outcome::Abort {
                reason,
                verification,
            }) => self.request_abort(m, &reason, verification.as_ref()).await,
            Err(StepError::LeaseLost) => Ok(Progress::LeaseLost),
            Err(StepError::Failed(err)) if m.step.can_abort() && !m.abort_requested => {
                self.request_abort(m, &err.to_string(), None).await
            }
            Err(StepError::Failed(err)) => Err(err),
        }
    }

    async fn record(&self, m: &TenantMove, change: &StepChange) -> Result<Progress, AppError> {
        let recorded = self
            .deps
            .store
            .advance(m.id, &self.owner, m.step, change)
            .await?;
        let Some(next) = recorded else {
            // Lost the lease, or an abort was requested meanwhile: look again.
            return Ok(match self.reread(m).await? {
                Some(current) => Progress::Continue(current),
                None => Progress::LeaseLost,
            });
        };
        let now = self.deps.clock.now();
        if next.step != m.step {
            let took = (now - m.step_started_at).as_seconds_f64().max(0.0);
            metrics::histogram!(STEP_SECONDS, "step" => m.step.as_str(), "mode" => m.mode.as_str())
                .record(took);
        }
        record_fence_end(now, m, change, &next);
        tracing::info!(
            move_id = %m.id, tenant = %m.tenant, from = %m.from, to = %m.to,
            step = %next.step, error = next.error.as_deref().unwrap_or_default(),
            "tenant move step recorded"
        );
        Ok(Progress::Continue(next))
    }

    async fn request_abort(
        &self,
        m: &TenantMove,
        reason: &str,
        verification: Option<&Value>,
    ) -> Result<Progress, AppError> {
        tracing::warn!(move_id = %m.id, tenant = %m.tenant, step = %m.step, reason, "tenant move aborting");
        let next = self
            .deps
            .store
            .request_abort(m.id, reason, verification)
            .await?;
        Ok(Progress::Continue(next))
    }

    /// Releases `m` and leaves it unclaimable for `pause` (`Outcome::Defer`).
    async fn defer(&self, m: &TenantMove, pause: Duration) -> Result<Progress, AppError> {
        let until = self.deps.clock.now() + pause;
        self.deps.store.defer(m.id, &self.owner, until).await?;
        let current = self.deps.store.get(m.id).await?;
        Ok(Progress::Rest(current.unwrap_or_else(|| m.clone())))
    }

    /// The move as stored, while this node still holds its lease.
    async fn reread(&self, m: &TenantMove) -> Result<Option<TenantMove>, AppError> {
        let current = self.deps.store.get(m.id).await?;
        Ok(current.filter(|c| c.lease_owner.as_deref() == Some(self.owner.as_str())))
    }

    /// Sets `rustdrive_tenant_moves{state}` for every step a move can rest in.
    pub async fn report(&self) -> Result<(), AppError> {
        let counts = self.deps.store.unfinished().await?;
        for step in MoveStep::ALL.into_iter().filter(|s| !s.is_finished()) {
            let n = counts
                .iter()
                .find(|(s, _)| *s == step)
                .map_or(0, |(_, n)| *n);
            #[allow(clippy::cast_precision_loss, reason = "a count of moves")]
            metrics::gauge!(MOVES, "state" => step.as_str()).set(n as f64);
        }
        Ok(())
    }
}

/// The step function of `m.step` (or the abort, when one is pending).
async fn run_step(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    if m.abort_requested && m.step.can_abort() {
        return abort::run(ctx, m).await;
    }
    if m.mode == MoveMode::Online {
        return online::run_step(ctx, m).await;
    }
    match m.step {
        MoveStep::Planned => planned(ctx, m).await,
        MoveStep::Preparing => fence::prepare(ctx, m).await,
        MoveStep::Fencing => fence::fence(ctx, m).await,
        MoveStep::Draining => drain::drain(ctx, m).await,
        MoveStep::Copying => copy(ctx, m).await,
        MoveStep::Verifying => verify(ctx, m).await,
        MoveStep::CuttingOver => cutover::cut_over(ctx, m).await,
        MoveStep::CleanupPending => Ok(cutover::cleanup(ctx, m)),
        MoveStep::Done | MoveStep::Aborted => Ok(Outcome::Rest),
        // Online steps: a fenced move never records them (catalog 1240 refuses them).
        MoveStep::Syncing
        | MoveStep::CatchingUp
        | MoveStep::Quiescing
        | MoveStep::FinalSync
        | MoveStep::PostVerifying => Err(StepError::Failed(AppError::internal(format!(
            "a fenced move is at the online step {}",
            m.step
        )))),
    }
}

/// `planned`: the start checks again, at run time.
async fn planned(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    let plan = estimate::Plan {
        tenant: m.tenant,
        from: &m.from,
        to: &m.to,
        epoch: m.from_epoch,
        force: m.force,
    };
    match estimate::check(ctx.deps, ctx.settings, &plan).await {
        Ok(_) => Ok(Outcome::To(StepChange::to(MoveStep::Preparing))),
        Err(err) => Ok(Outcome::abort(err.detail().to_owned())),
    }
}

/// `copying`: every table of the manifest in order, then the destination's sequences past
/// every copied value. A resumed copy starts over: each table copy replaces what the
/// destination holds of the tenant.
async fn copy(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    let mover = &ctx.deps.mover;
    for table in mover.tables() {
        if let Some(reason) = fence::over_budget(ctx, m) {
            return Ok(Outcome::abort(reason));
        }
        ctx.hold(m).await?;
        mover.copy_table(&m.from, &m.to, m.tenant, &table).await?;
    }
    ctx.hold(m).await?;
    mover.advance_sequences(&m.from, &m.to).await?;
    if let Some(reason) = fence::over_budget(ctx, m) {
        return Ok(Outcome::abort(reason));
    }
    Ok(Outcome::To(StepChange::to(MoveStep::Verifying)))
}

/// `verifying`: every table's count and checksum, and the audit chain's head, equal on both
/// shards. A mismatch aborts with the report, which names each table that differs; so does
/// the fenced-time budget, checked before each table.
async fn verify(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    let (deps, mut tables, mut differ) = (ctx.deps, Vec::new(), Vec::new());
    for table in deps.mover.tables() {
        if let Some(reason) = fence::over_budget(ctx, m) {
            return Ok(Outcome::abort(reason));
        }
        let source = deps.mover.checksum(&m.from, m.tenant, &table).await?;
        let copied = deps.mover.checksum(&m.to, m.tenant, &table).await?;
        let matches = source == copied;
        if !matches {
            differ.push(table.clone());
        }
        tables.push(json!({
            "table": table, "rows": source.rows, "digest": source.digest,
            "copied_rows": copied.rows, "matches": matches,
        }));
    }
    let head = deps.control.audit_head(&m.from, m.tenant).await?;
    let copied_head = deps.control.audit_head(&m.to, m.tenant).await?;
    let heads_match = head == copied_head;
    if !heads_match {
        differ.push("audit chain head".to_owned());
    }
    let report = json!({
        "tables": tables,
        "audit_head": {
            "seq": head.as_ref().map(|h| h.seq),
            "hash": head.as_ref().map(|h| hex(&h.hash)),
            "matches": heads_match,
        },
    });
    if !differ.is_empty() {
        return Ok(Outcome::Abort {
            reason: format!("verification failed: {}", differ.join(", ")),
            verification: Some(report),
        });
    }
    if let Some(reason) = fence::over_budget(ctx, m) {
        return Ok(Outcome::abort(reason));
    }
    Ok(Outcome::To(StepChange {
        verification: Some(report),
        ..StepChange::to(MoveStep::CuttingOver)
    }))
}

pub(super) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// `rustdrive_tenant_fenced_seconds` (and for an online move
/// `rustdrive_tenant_move_fence_attempts_total`) when recording `change` of `m` ended its fence:
/// a fenced move at `cleanup_pending`, an online move at `post_verifying` (cut over) or
/// unfenced, either aborted while fenced.
fn record_fence_end(now: Timestamp, m: &TenantMove, change: &StepChange, next: &TenantMove) {
    let Some(fenced_at) = m.fenced_at else {
        return;
    };
    let result = match (m.mode, next.step) {
        (_, MoveStep::Aborted) => "aborted",
        (MoveMode::Online, _) if change.unfenced => "unfenced",
        (MoveMode::Online, MoveStep::PostVerifying)
        | (MoveMode::Fenced, MoveStep::CleanupPending) => "cut_over",
        _ => return,
    };
    let fenced = (now - fenced_at).as_seconds_f64().max(0.0);
    metrics::histogram!(FENCED_SECONDS, "mode" => m.mode.as_str()).record(fenced);
    if m.mode == MoveMode::Online {
        metrics::counter!(FENCE_ATTEMPTS, "result" => result).increment(1);
    }
}

/// The `tenants.mover` catalog singleton (T11): runs every claimable move, one after the
/// other, and reports the unfinished moves by step.
#[derive(Debug)]
pub struct MoverTask {
    mover: Mover,
    interval: Duration,
}

impl MoverTask {
    pub const NAME: &'static str = "tenants.mover";

    pub fn new(mover: Mover, interval: Duration) -> Self {
        Self { mover, interval }
    }
}

#[async_trait]
impl SingletonTask for MoverTask {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn interval(&self) -> Duration {
        self.interval
    }

    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        self.mover.report().await?;
        while guard.still_held().await {
            let Some(claimed) = self.mover.claim(None).await? else {
                break;
            };
            // A move whose step failed is backed off (and logged), so the next claim finds
            // another move; only a catalog that cannot record the back-off ends the tick.
            if let Err(err) = self.mover.run(&claimed).await {
                self.mover.back_off(&claimed, &err).await?;
            }
        }
        self.mover.report().await
    }
}
