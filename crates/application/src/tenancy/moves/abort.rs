//! Aborting a move before cut-over (T16): whatever step it reached, the tenant ends `active`
//! on the source with its placement pointing there, and the destination holds nothing of it.
//!
//! An abort is first recorded (`abort_requested`, with its reason), then carried out by the
//! lease holder in place of the next step, and finally recorded as `aborted`. Every undo is
//! idempotent, so an abort interrupted by a crash is finished by the next node:
//!
//! 1. from `preparing` on: the destination's import `departed`, then its copied rows purged in
//!    batches (never blob objects: keys do not name the shard, T19);
//! 2. from `fencing` on: the source back to `active` and the placement `active` on the source
//!    at its old epoch.
//!
//! An abort in `planned` changed nothing, so it undoes nothing.

use rustdrive_domain::shard::PlacementState;

use super::machine::{Ctx, Outcome, StepError};
use crate::ports::tenant_moves::{MoveStep, StepChange, TenantMove};

pub(super) async fn run(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    if m.step >= MoveStep::Preparing {
        empty_destination(ctx, m).await?;
    }
    if m.step >= MoveStep::Fencing {
        let deps = ctx.deps;
        ctx.hold(m).await?;
        deps.control.unfence(&m.from, m.tenant).await?;
        ctx.hold(m).await?;
        deps.store
            .set_placement(m.tenant, &m.from, m.from_epoch, PlacementState::Active)
            .await?;
    }
    Ok(Outcome::To(StepChange::to(MoveStep::Aborted)))
}

/// Marks the destination's import departed and purges what the copy wrote there.
async fn empty_destination(ctx: &Ctx<'_>, m: &TenantMove) -> Result<(), StepError> {
    let deps = ctx.deps;
    ctx.hold(m).await?;
    let discarded = deps
        .control
        .discard_import(&m.to, m.tenant, m.to_epoch())
        .await?;
    if !discarded {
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
