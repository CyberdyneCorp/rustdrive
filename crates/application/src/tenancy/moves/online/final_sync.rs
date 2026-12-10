//! The fence of an online move (L8, L16): `fencing` with the short lock timeout, `draining`,
//! `final_sync`, and the budget that bounds them.
//!
//! - `fencing`: the fenced move's fence, with `move.online.fence_lock_timeout_ms` per attempt
//!   (a waiting exclusive lock queues the tenant's readers too, so it waits briefly). A lock
//!   never granted leaves the tenant unfenced and the move back in `catching_up`.
//! - `draining`: the fenced move's drain; with claims paused before the fence, it only waits
//!   for the audit writer's and the dispatcher's next tick.
//! - `final_sync`: the marker (a `move_markers` row and a logical message in one source
//!   transaction) emitted once per fence and recorded, then awaited on the destination; once
//!   applied, the subscription is disabled, so nothing more is applied; then the copied
//!   tables the publication leaves out ([`super::COPIED_UNDER_FENCE`]) are copied as the fenced
//!   move copies them.
//!
//! The fence lasts at most `move.online.max_fence_seconds`: the calls under the fence run
//! within what is left of it ([`within_budget`]), and a step that finds it spent unfences
//! ([`unfence`]): the subscription enabled again, claims resumed, the source and its
//! placement `active` (always safe: the source still owns the tenant), and the move back in
//! `catching_up`. Every fence attempt counts (`tenant_moves.fence_attempts`, a lock never
//! granted too); one that fails after `move.online.max_fence_attempts` aborts the move.

use std::time::Duration;

use rustdrive_domain::shard::PlacementState;

use super::{COPIED_UNDER_FENCE, Replication};
use crate::ports::tenant_moves::{MoveStep, StepChange, TenantMove};
use crate::ports::tenant_replicator::ReplicatedMove;
use crate::tenancy::moves::abort;
use crate::tenancy::moves::machine::{Ctx, FENCE_ATTEMPTS, Outcome, StepError};

/// `fencing`: up to `fence_lock_attempts` waits of `fence_lock_timeout` for the gate lock.
///
/// The attempt's start is recorded first (`replication.fence_started`), and the fence budget
/// counts from it: a node that dies fenced, before `draining` is recorded, leaves the next
/// node the time already spent fenced, so that node unfences once the budget is spent instead
/// of starting it over.
pub(super) async fn fence(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    let mut state = Replication::of(m);
    let Some(started) = state.fence_started else {
        state.fence_started = Some(ctx.now());
        return Ok(Outcome::To(StepChange {
            replication: Some(state.to_value()),
            ..StepChange::default()
        }));
    };
    let online = &ctx.settings.online;
    let attempt = m.fence_attempts + 1;
    if !take_fence(ctx, m).await? {
        // A node that died in this step may have fenced the tenant: give its writes back
        // (nothing to do otherwise; the gate does not lock the residency row).
        abort::restore_source(ctx, m).await?;
        let reason = format!(
            "the fence lock was not granted in {} waits of {} ms",
            online.fence_lock_attempts,
            online.fence_lock_timeout.as_millis()
        );
        return retry_or_abort(ctx, m, attempt, &reason).await;
    }
    ctx.set_placement(m, &m.from, m.from_epoch, PlacementState::Moving)
        .await?;
    state.fence_started = None;
    Ok(Outcome::To(StepChange {
        fenced_at: Some(started),
        fence_attempts: Some(attempt),
        replication: Some(state.to_value()),
        ..StepChange::to(MoveStep::Draining)
    }))
}

/// Fences the tenant on its source; `false` when the gate lock was not granted in time.
async fn take_fence(ctx: &Ctx<'_>, m: &TenantMove) -> Result<bool, StepError> {
    let online = &ctx.settings.online;
    for _ in 0..online.fence_lock_attempts.max(1) {
        let lease = ctx.lease(m);
        let tried = ctx
            .deps
            .control
            .fence(
                &m.from,
                m.tenant,
                m.from_epoch,
                online.fence_lock_timeout,
                &lease,
            )
            .await;
        if lease.check(tried)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `draining`: nothing of the tenant still running or queued on the source.
pub(super) async fn drain(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    ctx.hold(m).await?;
    let status = ctx.deps.control.drain_status(&m.from, m.tenant);
    let Some(status) = within_budget(ctx, m, status).await? else {
        return unfence(ctx, m).await;
    };
    if status.is_drained() {
        return Ok(Outcome::To(StepChange::to(MoveStep::FinalSync)));
    }
    Ok(Outcome::Wait(ctx.settings.online.fence_poll))
}

/// `final_sync`: the marker emitted (and recorded), applied on the destination, the
/// subscription disabled, then the unpublished copied tables copied (each copy replaces what
/// the destination holds of the tenant, so a repeated step copies them again).
pub(super) async fn final_sync(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    ctx.hold(m).await?;
    match within_budget(ctx, m, sync_under_fence(ctx, m)).await? {
        Some(outcome) => Ok(outcome),
        None => unfence(ctx, m).await,
    }
}

async fn sync_under_fence(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    let replicator = &ctx.deps.replicator;
    let rm = ReplicatedMove::of(m);
    let mut state = Replication::of(m);
    let Some(marker) = state.marker else {
        state.marker = Some(replicator.emit_marker(&rm, m.fence_attempts).await?);
        return Ok(Outcome::To(StepChange {
            replication: Some(state.to_value()),
            ..StepChange::default()
        }));
    };
    if !replicator.applied_through(&rm, marker).await? {
        return Ok(Outcome::Wait(ctx.settings.online.fence_poll));
    }
    replicator.disable(&rm).await?;
    let mover = &ctx.deps.mover;
    for table in mover.tables() {
        if !COPIED_UNDER_FENCE.contains(&table.as_str()) {
            continue;
        }
        ctx.hold(m).await?;
        mover.copy_table(&m.from, &m.to, m.tenant, &table).await?;
    }
    Ok(Outcome::To(StepChange::to(MoveStep::Verifying)))
}

/// What is left of the fence budget (`move.online.max_fence_seconds` from `fenced_at`); `None`
/// once the tenant has been fenced longer, or when it is not fenced (nothing to bound).
fn budget_left(ctx: &Ctx<'_>, m: &TenantMove) -> Option<Duration> {
    let deadline = m.fenced_at? + ctx.settings.online.max_fence;
    Duration::try_from(deadline - ctx.now()).ok()
}

/// The tenant has been fenced longer than `move.online.max_fence_seconds`.
pub(super) fn over_budget(ctx: &Ctx<'_>, m: &TenantMove) -> bool {
    m.fenced_at.is_some() && budget_left(ctx, m).is_none()
}

/// Runs `work` under the fence within what is left of the budget, so no single call (a drain
/// check, the marker wait, a copy, a checksum) holds the fence past `max_fence_seconds`.
/// `None` when the budget is spent first: the caller unfences. Cancelling `work` drops its
/// connection, which rolls back what it had started.
pub(super) async fn within_budget<T, E: Into<StepError>>(
    ctx: &Ctx<'_>,
    m: &TenantMove,
    work: impl Future<Output = Result<T, E>>,
) -> Result<Option<T>, StepError> {
    if m.fenced_at.is_none() {
        return work.await.map(Some).map_err(Into::into);
    }
    let Some(left) = budget_left(ctx, m) else {
        return Ok(None);
    };
    match tokio::time::timeout(left, work).await {
        Ok(done) => done.map(Some).map_err(Into::into),
        Err(_spent) => Ok(None),
    }
}

/// Gives the tenant its writes back and returns to `catching_up` (L16); aborts instead when
/// this was the last allowed fence attempt.
pub(super) async fn unfence(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    let reason = format!(
        "fenced longer than move.online.max_fence_seconds ({} s)",
        ctx.settings.online.max_fence.as_secs()
    );
    if m.fence_attempts >= ctx.settings.online.max_fence_attempts {
        return Ok(Outcome::abort(format!(
            "{reason} in {} attempts",
            m.fence_attempts
        )));
    }
    ctx.hold(m).await?;
    ctx.deps.replicator.enable(&ReplicatedMove::of(m)).await?;
    abort::restore_source(ctx, m).await?;
    tracing::warn!(move_id = %m.id, tenant = %m.tenant, attempt = m.fence_attempts, "{reason}; unfenced");
    back_to_catching_up(ctx, m, m.fence_attempts, true).await
}

/// A fence attempt that never fenced: back to `catching_up`, or an abort after the last one.
async fn retry_or_abort(
    ctx: &Ctx<'_>,
    m: &TenantMove,
    attempt: u32,
    reason: &str,
) -> Result<Outcome, StepError> {
    if attempt >= ctx.settings.online.max_fence_attempts {
        // Never fenced, so the abort records no fenced time: count the attempt that ends here.
        metrics::counter!(FENCE_ATTEMPTS, "result" => "aborted").increment(1);
        return Ok(Outcome::abort(format!("{reason}, in {attempt} attempts")));
    }
    tracing::warn!(move_id = %m.id, tenant = %m.tenant, attempt, "{reason}; retrying");
    back_to_catching_up(ctx, m, attempt, false).await
}

/// Claims resumed, the marker and the attempt's start forgotten, the move back in
/// `catching_up`.
async fn back_to_catching_up(
    ctx: &Ctx<'_>,
    m: &TenantMove,
    attempts: u32,
    unfenced: bool,
) -> Result<Outcome, StepError> {
    super::resume_claims(ctx, m).await?;
    let state = Replication {
        marker: None,
        fence_started: None,
        ..Replication::of(m)
    };
    Ok(Outcome::To(StepChange {
        replication: Some(state.to_value()),
        fence_attempts: Some(attempts),
        unfenced,
        ..StepChange::to(MoveStep::CatchingUp)
    }))
}
