//! `preparing` and `fencing` (T16), and the fenced-time budget.
//!
//! The fence takes the tenant's gate lock exclusively on the source (T5): it waits for every
//! in-flight transaction of the tenant, holds new ones back while it flips the residency to
//! `fenced`, and releases. From then on the tenant's transactions on the source are read-only,
//! so its writes get `tenant_moving` and nothing new is written there. The placement turns
//! `moving` afterwards: it is only a routing hint, the residency is what refuses writes.

use rustdrive_domain::shard::PlacementState;

use super::machine::{Ctx, Outcome, StepError};
use crate::ports::tenant_moves::{MoveStep, StepChange, TenantMove};

/// `preparing`: the destination `importing` at the next epoch, before any row arrives.
pub(super) async fn prepare(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    let lease = ctx.lease(m);
    let begun = ctx
        .deps
        .control
        .begin_import(&m.to, m.tenant, m.to_epoch(), &lease)
        .await;
    lease.check(begun)?;
    Ok(Outcome::To(StepChange::to(MoveStep::Fencing)))
}

/// `fencing`: the source `fenced` (up to `fence_attempts` lock waits of `fence_lock_timeout`),
/// then the placement `moving`. Aborts when the lock is never granted.
pub(super) async fn fence(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    let settings = ctx.settings;
    let mut fenced = false;
    for _ in 0..settings.fence_attempts.max(1) {
        let lease = ctx.lease(m);
        let attempt = ctx
            .deps
            .control
            .fence(
                &m.from,
                m.tenant,
                m.from_epoch,
                settings.fence_lock_timeout,
                &lease,
            )
            .await;
        fenced = lease.check(attempt)?;
        if fenced {
            break;
        }
    }
    if !fenced {
        return Ok(Outcome::abort(format!(
            "the fence lock was not granted in {} attempts of {} s: the tenant's transactions \
             kept it busy",
            settings.fence_attempts,
            settings.fence_lock_timeout.as_secs()
        )));
    }
    ctx.set_placement(m, &m.from, m.from_epoch, PlacementState::Moving)
        .await?;
    Ok(Outcome::To(StepChange {
        fenced_at: Some(m.fenced_at.unwrap_or_else(|| ctx.now())),
        ..StepChange::to(MoveStep::Draining)
    }))
}

/// An abort reason when the tenant has been fenced longer than `move.max_fenced_seconds` and
/// the move was not forced: past the budget, the move gives the tenant its writes back
/// rather than keep them fenced.
pub(super) fn over_budget(ctx: &Ctx<'_>, m: &TenantMove) -> Option<String> {
    let fenced_at = m.fenced_at?;
    let fenced = ctx.now() - fenced_at;
    let budget = ctx.settings.max_fenced;
    (!m.force && fenced > budget).then(|| {
        format!(
            "fenced for {} s, over move.max_fenced_seconds ({} s); retry with --force in a \
             maintenance window",
            fenced.whole_seconds(),
            budget.as_secs()
        )
    })
}
