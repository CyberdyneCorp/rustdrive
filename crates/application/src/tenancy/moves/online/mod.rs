//! The online tenant move (phase 9, decisions L1–L17): the steps that stream a tenant to its
//! destination with logical replication before a short fence, on top of the fenced move's
//! state machine ([`super`]).
//!
//! ```text
//! planned → preparing → syncing → catching_up → quiescing → fencing → draining → final_sync
//!        → verifying → cutting_over → post_verifying → cleanup_pending → done
//!                          ▲                          │          │           │
//!                          └──── unfence (L16) ───────┴──────────┴───────────┘
//! ```
//!
//! - `sync`: `planned` (the fenced move's checks, the prerequisites probe, the concurrency
//!   limits), `preparing` (destination `importing`, publication and subscription) and
//!   `syncing` (every table `ready`).
//! - `catchup`: `catching_up` (tracking on, lag under the thresholds over stable samples).
//! - `quiesce`: `quiescing` (job claims paused until no job of the tenant runs).
//! - `final_sync`: `fencing` with the short lock timeout, `draining`, `final_sync` (the marker
//!   applied, the subscription disabled) and the fence budget: past
//!   `move.online.max_fence_seconds` the move unfences and returns to `catching_up`, and
//!   aborts after `move.online.max_fence_attempts`.
//! - `pass1`: verification pass 1 in `catching_up` (L15), chunk by chunk, before the lag
//!   samples.
//! - `verify`: `verifying` under the fence (pass 2, or the full checksum).
//! - `cutover`: `cutting_over` (the destination's subscription dropped first, sequences
//!   advanced, the destination's snapshot exported for pass 3, then the fenced move's
//!   cut-over).
//! - `post_verify`: `post_verifying` (the source's publication and slots dropped, then
//!   verification pass 3 on the snapshot) and `cleanup_pending`, which keeps the source rows
//!   while pass 3 holds them.
//!
//! Before the fence every step leaves the tenant writable on its source; replication runs
//! inside PostgreSQL, so a mover that dies loses nothing: another node resumes the step, and
//! every step is idempotent. Waits that can last (the initial sync, the lag, the concurrency
//! limits, a shard unreachable before the fence) defer the move (`move.online` recheck)
//! instead of holding the `tenants.mover` singleton. A table sync that a worker error stopped is
//! restarted a few times (L10); any other replication error, a lost slot, retained WAL over its share of
//! `max_slot_wal_keep_size` or a sync longer than `move.online.max_sync_hours` aborts; the
//! abort resumes the claims, unfences, tears the replication down (destination first) and
//! purges the destination (L11). The rows travel through
//! [`TenantReplicator`](crate::ports::tenant_replicator::TenantReplicator).

mod catchup;
mod cutover;
mod final_sync;
mod pass1;
mod post_verify;
mod quiesce;
mod sync;
#[cfg(test)]
mod sync_tests;
#[cfg(test)]
mod tests;
mod unwired;
mod verify;
#[cfg(test)]
mod verify_tests;

use std::time::Duration;

use rustdrive_domain::Timestamp;
use rustdrive_domain::shard::{MoveModeRequest, VerifyMode};
use serde_json::{Value, json};

use super::estimate::{self, Estimate, Plan};
use super::machine::{Ctx, Outcome, StepError};
use super::{MoveDeps, MoveRequest, MoveSettings};
use crate::error::{AppError, ErrorCode};
use crate::ports::tenant_moves::{MoveMode, MoveStep, TenantMove};
use crate::ports::tenant_replicator::{
    Lsn, ProbeReport, ReplicatedMove, ReplicationProgress, ReplicationSide,
};

pub use post_verify::{POST_VERIFY, source_held};
pub use unwired::UnwiredReplicator;

/// Copied tables the publication leaves out (L5): `relationship_outbox` (manifest rule
/// `CopyRenumbered`) keeps changing on the source while the tenant writes and is drained under
/// the fence. Where no relay delivers it (`authz.backend = "postgres"`) the drain does not wait
/// for it, so `final_sync` copies these tables under the fence, as the fenced move does.
pub const COPIED_UNDER_FENCE: &[&str] = &["relationship_outbox"];

/// How an online move runs (`move.online.*`, L10, L14–L16).
#[derive(Debug, Clone, PartialEq)]
pub struct OnlineSettings {
    /// The most WAL the subscription may trail the source by before the fence.
    pub fence_max_lag_bytes: u64,
    /// The longest replication lag allowed before the fence.
    pub fence_max_lag: Duration,
    /// Consecutive samples within both lag limits before the fence.
    pub fence_stable_samples: u32,
    /// The pause between two lag samples.
    pub sample_interval: Duration,
    /// How long one attempt to take the fence lock waits for the tenant's transactions.
    pub fence_lock_timeout: Duration,
    /// Attempts to take the fence lock before the move returns to `catching_up`.
    pub fence_lock_attempts: u32,
    /// The longest the tenant stays fenced before the move unfences.
    pub max_fence: Duration,
    /// Fence attempts (fenced, or the lock not granted) before the move aborts.
    pub max_fence_attempts: u32,
    /// How long the replication may run before the fence (`syncing`, `catching_up`).
    pub max_sync: Duration,
    /// The share of the source's `max_slot_wal_keep_size` the move's slots may retain.
    pub max_retained_wal_fraction: f64,
    /// Running online moves out of one source shard.
    pub max_per_source_shard: u32,
    /// Running online moves into one destination shard.
    pub max_per_destination_shard: u32,
    /// How long a move waiting on replication or a concurrency limit is left alone before it
    /// is checked again.
    pub recheck: Duration,
    /// The pause between two checks while the tenant is fenced.
    pub fence_poll: Duration,
    /// Rows per chunk of verification pass 1.
    pub verify_chunk_rows: u32,
    /// How long verification pass 3 may hold the destination's snapshot.
    pub post_verify_timeout: Duration,
}

impl Default for OnlineSettings {
    fn default() -> Self {
        Self {
            fence_max_lag_bytes: 16 * 1024 * 1024,
            fence_max_lag: Duration::from_millis(500),
            fence_stable_samples: 3,
            sample_interval: Duration::from_secs(1),
            fence_lock_timeout: Duration::from_millis(500),
            fence_lock_attempts: 3,
            max_fence: Duration::from_secs(5),
            max_fence_attempts: 3,
            max_sync: Duration::from_hours(24),
            max_retained_wal_fraction: 0.5,
            max_per_source_shard: 1,
            max_per_destination_shard: 1,
            recheck: Duration::from_secs(5),
            fence_poll: Duration::from_millis(50),
            verify_chunk_rows: 10_000,
            post_verify_timeout: Duration::from_hours(1),
        }
    }
}

/// The mode, verification and estimate a request resolves to.
#[derive(Debug, Clone, Copy)]
pub(super) struct Chosen {
    pub mode: MoveMode,
    pub verify_mode: VerifyMode,
    pub estimate: Estimate,
}

/// Resolves `request` for `plan` (L13): `fenced` runs the fenced move's checks; `online`
/// needs every prerequisite of the probe (409 naming each missing one); `auto` runs online
/// when the probe passes, else fenced when its estimate fits `move.max_fenced_seconds`, else
/// refuses naming both. `--verify incremental` is refused for a fenced move, and `--verify
/// full` for an online move whose full check would not fit `move.online.max_fence_seconds`.
/// A probe that cannot reach a shard is 503, never a fallback.
pub(super) async fn choose(
    deps: &MoveDeps,
    settings: &MoveSettings,
    plan: &Plan<'_>,
    request: &MoveRequest,
) -> Result<Chosen, AppError> {
    if request.mode == MoveModeRequest::Fenced {
        if request.verify == Some(VerifyMode::Incremental) {
            return Err(AppError::invalid(
                "--verify incremental applies to online moves only",
            ));
        }
        return fenced(deps, settings, plan).await;
    }
    let report = deps.replicator.probe(plan.from, plan.to).await?;
    if report.ready() {
        return online(deps, settings, plan, request.verify, &report).await;
    }
    let missing = report.describe_missing();
    if request.mode == MoveModeRequest::Online {
        return Err(AppError::conflict(format!(
            "an online move from {} to {} is not possible: {missing}",
            plan.from, plan.to
        )));
    }
    if request.verify == Some(VerifyMode::Incremental) {
        return Err(AppError::conflict(format!(
            "an online move is not possible ({missing}), and --verify incremental applies to \
             online moves only"
        )));
    }
    fenced(deps, settings, plan).await.map_err(|err| {
        if err.code().is_unavailable() {
            return err;
        }
        AppError::conflict(format!(
            "an online move is not possible ({missing}), and a fenced one is refused: {}",
            err.detail()
        ))
    })
}

async fn fenced(
    deps: &MoveDeps,
    settings: &MoveSettings,
    plan: &Plan<'_>,
) -> Result<Chosen, AppError> {
    let estimate = estimate::check(deps, settings, plan).await?;
    Ok(Chosen {
        mode: MoveMode::Fenced,
        verify_mode: VerifyMode::Full,
        estimate,
    })
}

/// An online move's checks: the fenced move's, without its budget (the fence stays short),
/// and the WAL estimate ([`wal_over_budget`]) unless `--force`.
async fn online(
    deps: &MoveDeps,
    settings: &MoveSettings,
    plan: &Plan<'_>,
    verify: Option<VerifyMode>,
    report: &ProbeReport,
) -> Result<Chosen, AppError> {
    let unbounded = Plan {
        force: true,
        ..*plan
    };
    let estimate = estimate::check(deps, settings, &unbounded).await?;
    if let Some(reason) = wal_over_budget(report, estimate, &settings.online, plan.force) {
        return Err(AppError::conflict(reason));
    }
    let max_fence = settings.online.max_fence.as_secs();
    if verify == Some(VerifyMode::Full) && estimate.seconds > max_fence {
        // The full checksum runs under the fence, which never outlasts max_fence_seconds.
        return Err(AppError::conflict(format!(
            "--verify full checks the tenant under the fence, estimated at {} s for {} rows, \
             over move.online.max_fence_seconds ({max_fence} s); verify incrementally or move \
             with --mode fenced in a maintenance window",
            estimate.seconds, estimate.rows
        )));
    }
    let automatic = if estimate.under_a_second() {
        VerifyMode::Full
    } else {
        VerifyMode::Incremental
    };
    Ok(Chosen {
        mode: MoveMode::Online,
        verify_mode: verify.unwrap_or(automatic),
        estimate,
    })
}

/// Why the source would retain too much WAL during the initial sync (L10): its WAL rate
/// times the sync's estimated duration (the tenant's rows at the copy rate of
/// [`estimate::ROWS_PER_SECOND`]) over `move.online.max_retained_wal_fraction` of its
/// `max_slot_wal_keep_size`. `None` when it fits, with `--force`, or when the probe could not
/// measure the rate: the sampled retained WAL ([`unhealthy`]) still aborts such a sync.
pub(super) fn wal_over_budget(
    report: &ProbeReport,
    estimate: Estimate,
    online: &OnlineSettings,
    force: bool,
) -> Option<String> {
    if force {
        return None;
    }
    let sync = Duration::from_secs(estimate.rows.div_ceil(estimate::ROWS_PER_SECOND));
    let reason = report
        .source_wal?
        .over_budget(sync, online.max_retained_wal_fraction)?;
    Some(format!(
        "{reason}; move with --force to rely on the retained-WAL abort, or with --mode fenced"
    ))
}

/// The step function of an online move at `m.step`.
pub(super) async fn run_step(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    match m.step {
        MoveStep::Planned => sync::planned(ctx, m).await,
        MoveStep::Preparing => sync::prepare(ctx, m).await,
        MoveStep::Syncing => sync::syncing(ctx, m).await,
        MoveStep::CatchingUp => catchup::catch_up(ctx, m).await,
        MoveStep::Quiescing => quiesce::quiesce(ctx, m).await,
        MoveStep::Fencing => final_sync::fence(ctx, m).await,
        MoveStep::Draining => final_sync::drain(ctx, m).await,
        MoveStep::FinalSync => final_sync::final_sync(ctx, m).await,
        MoveStep::Verifying => verify::verify(ctx, m).await,
        MoveStep::CuttingOver => cutover::cut_over(ctx, m).await,
        MoveStep::PostVerifying => post_verify::post_verify(ctx, m).await,
        MoveStep::CleanupPending => Ok(post_verify::cleanup(ctx, m)),
        MoveStep::Done | MoveStep::Aborted => Ok(Outcome::Rest),
        MoveStep::Copying => Err(StepError::Failed(AppError::internal(
            "an online move is at the fenced copy step",
        ))),
    }
}

/// Resumes the tenant's job claims on the source (an abort, an unfence, cut-over).
pub(super) async fn resume_claims(ctx: &Ctx<'_>, m: &TenantMove) -> Result<(), StepError> {
    ctx.hold(m).await?;
    ctx.deps
        .control
        .pause_claims(&m.from, m.tenant, false)
        .await?;
    Ok(())
}

/// The replication part of an abort (L11): the destination's subscription first, so nothing
/// is applied after it, then the source's slots and publication. Every attempt tries both
/// sides, so a reachable source stops retaining WAL while the destination is down; the abort
/// fails (and backs off, to retry) while either side fails, so the destination is purged only
/// once its teardown succeeded.
pub(super) async fn abort(ctx: &Ctx<'_>, m: &TenantMove) -> Result<(), StepError> {
    let rm = ReplicatedMove::of(m);
    let mut failed = None;
    for side in [ReplicationSide::Destination, ReplicationSide::Source] {
        ctx.hold(m).await?;
        let torn = ctx
            .deps
            .replicator
            .teardown(rm.shard(side), side, m.id)
            .await;
        if let Err(err) = torn {
            tracing::warn!(move_id = %m.id, side = side.as_str(), error = %err, "replication teardown failed; retrying later");
            failed.get_or_insert(err);
        }
    }
    failed.map_or(Ok(()), |err| Err(err.into()))
}

/// A step before the fence (`syncing`, `catching_up`) that could not reach a shard: the move
/// waits, deferred, while its replication is younger than `move.online.max_sync_hours`, then
/// aborts. The tenant keeps writing on its source meanwhile. Any other error fails the step.
pub(super) fn unreachable(
    ctx: &Ctx<'_>,
    m: &TenantMove,
    err: AppError,
) -> Result<Outcome, StepError> {
    if !err.is(ErrorCode::ShardUnavailable) {
        return Err(err.into());
    }
    if let Some(overdue) = sync_overdue(ctx.now(), m, ctx.settings.online.max_sync) {
        return Ok(Outcome::abort(format!("{}; {overdue}", err.detail())));
    }
    tracing::warn!(move_id = %m.id, tenant = %m.tenant, step = %m.step, error = %err, "a shard of the online move is unreachable; waiting");
    Ok(Outcome::Defer(ctx.settings.online.recheck))
}

/// The counts the operator API shows of an online move's replication record (tui-console
/// K12), read by [`Replication::of`] so they follow its format. Nothing else of the record
/// leaves the move: it names slots, and pass 1's checkpoints hold key values of tenant rows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReplicationCounts {
    /// How often `syncing` restarted a stopped table sync.
    pub sync_restarts: u32,
    /// Chunks verification pass 1 has compared.
    pub pass1_chunks: u64,
}

impl ReplicationCounts {
    pub fn of(m: &TenantMove) -> Self {
        let replication = Replication::of(m);
        Self {
            sync_restarts: replication.sync_restarts,
            pass1_chunks: replication.pass1.chunks,
        }
    }
}

/// What an online move's steps remember across nodes (`tenant_moves.replication`).
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Replication {
    /// The publication's, subscription's and main slot's name.
    pub name: Option<String>,
    pub subscription_oid: Option<u32>,
    /// When `preparing` created the replication (unix seconds): `move.online.max_sync_hours`
    /// counts from here.
    pub since: Option<i64>,
    /// When the current fence attempt started, recorded in `fencing` before the fence is
    /// taken (L16): `fenced_at` counts from here.
    pub fence_started: Option<Timestamp>,
    /// The current fence's marker, once emitted (L8).
    pub marker: Option<Lsn>,
    /// `quiescing` already gave the running jobs a second chance.
    pub quiesce_retried: bool,
    /// How often `syncing` restarted a table sync that a worker error stopped (L10).
    pub sync_restarts: u32,
    /// The destination's sync error count when `syncing` ended: `syncing` judges its errors
    /// by its restarts, so only errors beyond it fail a later step.
    pub excused_sync_errors: u64,
    /// Since when (unix seconds) a copied table of the enabled subscription has had no
    /// table-sync slot on the source (L10): past a grace the move aborts.
    pub slotless_since: Option<i64>,
    /// Verification pass 1's progress (L15).
    pub pass1: pass1::Pass1,
    /// The destination's snapshot exported at cut-over for pass 3.
    pub snapshot: Option<post_verify::Snapshot>,
}

impl Replication {
    pub fn of(m: &TenantMove) -> Self {
        let Some(value) = m.replication.as_ref() else {
            return Self::default();
        };
        let text = |key: &str| value.get(key).and_then(Value::as_str);
        Self {
            name: text("name").map(str::to_owned),
            subscription_oid: value
                .get("subscription_oid")
                .and_then(Value::as_u64)
                .and_then(|oid| u32::try_from(oid).ok()),
            since: value.get("since").and_then(Value::as_i64),
            fence_started: value
                .get("fence_started_ms")
                .and_then(Value::as_i64)
                .and_then(from_unix_ms),
            marker: text("marker").and_then(Lsn::parse),
            quiesce_retried: value
                .get("quiesce_retried")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            sync_restarts: value
                .get("sync_restarts")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(0),
            excused_sync_errors: value
                .get("excused_sync_errors")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            slotless_since: value.get("slotless_since").and_then(Value::as_i64),
            pass1: value.get("pass1").map(pass1::Pass1::of).unwrap_or_default(),
            snapshot: value.get("snapshot").and_then(post_verify::Snapshot::of),
        }
    }

    pub fn to_value(&self) -> Value {
        json!({
            "name": self.name,
            "subscription_oid": self.subscription_oid,
            "since": self.since,
            "fence_started_ms": self.fence_started.map(unix_ms),
            "marker": self.marker.map(|lsn| lsn.to_string()),
            "quiesce_retried": self.quiesce_retried,
            "sync_restarts": self.sync_restarts,
            "excused_sync_errors": self.excused_sync_errors,
            "slotless_since": self.slotless_since,
            "pass1": self.pass1.to_value(),
            "snapshot": self.snapshot.as_ref().map(post_verify::Snapshot::to_value),
        })
    }
}

/// `at` in whole milliseconds since the epoch (rounded down, so a budget counted from it is
/// never longer).
fn unix_ms(at: Timestamp) -> i64 {
    i64::try_from(at.unix_timestamp_nanos().div_euclid(1_000_000)).unwrap_or(i64::MAX)
}

fn from_unix_ms(ms: i64) -> Option<Timestamp> {
    Timestamp::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000).ok()
}

/// Why replication `progress` must abort the move (L7, L10): an apply error, a sync error
/// beyond those of `syncing` ([`Replication::excused_sync_errors`]), a conflict, a lost slot,
/// retained WAL at its share of the source's limit (or no limit at all), or a replication
/// older than `move.online.max_sync_hours`.
pub(super) fn unhealthy(
    ctx: &Ctx<'_>,
    m: &TenantMove,
    progress: &ReplicationProgress,
) -> Option<String> {
    let excused = Replication::of(m).excused_sync_errors;
    let counted = ReplicationProgress {
        sync_errors: progress.sync_errors.saturating_sub(excused),
        ..progress.clone()
    };
    if let Some(failure) = counted.failure() {
        return Some(failure);
    }
    let online = &ctx.settings.online;
    let Some(fraction) = progress.retained_fraction() else {
        return Some("the source's max_slot_wal_keep_size is unbounded".to_owned());
    };
    if fraction >= online.max_retained_wal_fraction {
        return Some(format!(
            "the move's slots retain {} bytes of WAL, at least move.online.\
             max_retained_wal_fraction ({}) of the source's max_slot_wal_keep_size",
            progress.retained_wal_bytes, online.max_retained_wal_fraction
        ));
    }
    sync_overdue(ctx.now(), m, online.max_sync)
}

/// The replication has run longer than `max_sync`.
fn sync_overdue(now: Timestamp, m: &TenantMove, max_sync: Duration) -> Option<String> {
    let since = Replication::of(m).since?;
    let ran = now.unix_timestamp().saturating_sub(since);
    let limit = i64::try_from(max_sync.as_secs()).unwrap_or(i64::MAX);
    (ran > limit).then(|| {
        format!(
            "the replication ran {ran} s, over move.online.max_sync_hours ({} h)",
            max_sync.as_secs() / 3600
        )
    })
}
