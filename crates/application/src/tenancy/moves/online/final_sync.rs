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
//! The fence lasts at most `move.online.max_fence_seconds`: a step that finds it longer
//! unfences ([`unfence`]): the subscription enabled again, claims resumed, the source and its
//! placement `active` (always safe: the source still owns the tenant), and the move back in
//! `catching_up`. Every fence attempt counts (`tenant_moves.fence_attempts`, a lock never
//! granted too); one that fails after `move.online.max_fence_attempts` aborts the move.

use rustdrive_domain::shard::PlacementState;

use super::{COPIED_UNDER_FENCE, Replication};
use crate::ports::tenant_moves::{MoveStep, StepChange, TenantMove};
use crate::ports::tenant_replicator::ReplicatedMove;
use crate::tenancy::moves::abort;
use crate::tenancy::moves::machine::{Ctx, Outcome, StepError};

/// `fencing`: up to `fence_lock_attempts` waits of `fence_lock_timeout` for the gate lock.
pub(super) async fn fence(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    let online = &ctx.settings.online;
    let attempt = m.fence_attempts + 1;
    let mut fenced = false;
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
        fenced = lease.check(tried)?;
        if fenced {
            break;
        }
    }
    if !fenced {
        let reason = format!(
            "the fence lock was not granted in {} waits of {} ms",
            online.fence_lock_attempts,
            online.fence_lock_timeout.as_millis()
        );
        return retry_or_abort(ctx, m, attempt, &reason).await;
    }
    ctx.set_placement(m, &m.from, m.from_epoch, PlacementState::Moving)
        .await?;
    Ok(Outcome::To(StepChange {
        fenced_at: Some(ctx.now()),
        fence_attempts: Some(attempt),
        ..StepChange::to(MoveStep::Draining)
    }))
}

/// `draining`: nothing of the tenant still running or queued on the source.
pub(super) async fn drain(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    ctx.hold(m).await?;
    if over_budget(ctx, m) {
        return unfence(ctx, m).await;
    }
    let status = ctx.deps.control.drain_status(&m.from, m.tenant).await?;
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
    if over_budget(ctx, m) {
        return unfence(ctx, m).await;
    }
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
        if over_budget(ctx, m) {
            return unfence(ctx, m).await;
        }
        ctx.hold(m).await?;
        mover.copy_table(&m.from, &m.to, m.tenant, &table).await?;
    }
    Ok(Outcome::To(StepChange::to(MoveStep::Verifying)))
}

/// The tenant has been fenced longer than `move.online.max_fence_seconds`.
pub(super) fn over_budget(ctx: &Ctx<'_>, m: &TenantMove) -> bool {
    m.fenced_at
        .is_some_and(|fenced_at| ctx.now() - fenced_at > ctx.settings.online.max_fence)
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
        return Ok(Outcome::abort(format!("{reason}, in {attempt} attempts")));
    }
    tracing::warn!(move_id = %m.id, tenant = %m.tenant, attempt, "{reason}; retrying");
    back_to_catching_up(ctx, m, attempt, false).await
}

/// Claims resumed, the marker forgotten, the move back in `catching_up`.
async fn back_to_catching_up(
    ctx: &Ctx<'_>,
    m: &TenantMove,
    attempts: u32,
    unfenced: bool,
) -> Result<Outcome, StepError> {
    super::resume_claims(ctx, m).await?;
    let state = Replication {
        marker: None,
        ..Replication::of(m)
    };
    Ok(Outcome::To(StepChange {
        replication: Some(state.to_value()),
        fence_attempts: Some(attempts),
        unfenced,
        ..StepChange::to(MoveStep::CatchingUp)
    }))
}
