//! Aborting a move before cut-over (T16): whatever step it reached, the tenant ends `active`
//! on the source with its placement pointing there, and the destination holds nothing of it.
//!
//! An abort is first recorded (`abort_requested`, with its reason), then carried out by the
//! lease holder in place of the next step, and finally recorded as `aborted`. Every undo is
//! idempotent, so an abort interrupted by a crash is finished by the next node:
//!
//! 1. from `fencing` on: the source back to `active` and the placement `active` on the source
//!    at its old epoch, first, so the tenant gets its writes back even while the destination
//!    is unreachable;
//! 2. from `preparing` on: the destination's import `departed`, then its copied rows purged in
//!    batches (never blob objects: keys do not name the shard, T19). The destination is
//!    `importing` until then, so nothing reads it meanwhile. While it is down, the abort fails
//!    and is retried (the move backs off), with the tenant already served by its source.
//!
//! An abort in `planned` changed nothing, so it undoes nothing.
//!
//! An online move (phase 9, L11) also resumes the tenant's job claims with the source, then
//! tears its replication down, destination first, before the destination is purged, so no
//! apply can write the purged rows again ([`super::online::abort`]).

use rustdrive_domain::shard::PlacementState;

use super::machine::{Ctx, Outcome, StepError};
use super::online;
use crate::ports::tenant_moves::{MoveMode, MoveStep, StepChange, TenantMove};

pub(super) async fn run(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    let online = m.mode == MoveMode::Online && m.step >= MoveStep::Preparing;
    if online {
        online::resume_claims(ctx, m).await?;
    }
    if m.step >= MoveStep::Fencing {
        restore_source(ctx, m).await?;
    }
    if online {
        online::abort(ctx, m).await?;
    }
    if m.step >= MoveStep::Preparing {
        empty_destination(ctx, m).await?;
    }
    Ok(Outcome::To(StepChange::to(MoveStep::Aborted)))
}

/// Unfences the source and points the placement back at it, `active` at its old epoch.
pub(super) async fn restore_source(ctx: &Ctx<'_>, m: &TenantMove) -> Result<(), StepError> {
    let lease = ctx.lease(m);
    let unfenced = ctx
        .deps
        .control
        .unfence(&m.from, m.tenant, m.from_epoch, &lease)
        .await;
    lease.check(unfenced)?;
    ctx.set_placement(m, &m.from, m.from_epoch, PlacementState::Active)
        .await
}

/// Marks the destination's import departed and purges what the copy wrote there.
async fn empty_destination(ctx: &Ctx<'_>, m: &TenantMove) -> Result<(), StepError> {
    let deps = ctx.deps;
    let lease = ctx.lease(m);
    let discarded = deps
        .control
        .discard_import(&m.to, m.tenant, m.to_epoch(), &lease)
        .await;
    if !lease.check(discarded)? {
        return Ok(());
    }
    loop {
        ctx.hold(m).await?;
        let progress = deps
            .mover
            .purge_departed(&m.to, m.tenant, ctx.settings.batch_rows)
            .await?;
        if progress.done {
            return Ok(());
        }
    }
}
