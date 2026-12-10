//! `cutting_over` and `post_verifying` of an online move (L6, L11).
//!
//! Cut-over first drops the destination's side of the replication (the subscription,
//! detached from its slot, and the applied-key log), so no apply can follow; then it advances
//! the destination's sequences past every replicated value (sequences are not replicated) and
//! runs the fenced move's cut-over unchanged (destination `active` with `tenant.moved`,
//! placement on the destination at the new epoch, source `departed`), and clears the source's
//! claims pause. Like the fenced cut-over it repeats until every write is recorded and cannot
//! abort.
//!
//! `post_verifying` drops the source's side (walsender, main and table-sync slots,
//! publication) and rests in `cleanup_pending` for the source retention. Verification pass 3
//! (W2-VERIFY, `post_verify`) runs here first, off the fence.

use super::resume_claims;
use crate::ports::tenant_moves::{MoveStep, StepChange, TenantMove};
use crate::ports::tenant_replicator::ReplicationSide;
use crate::tenancy::moves::cutover::switch;
use crate::tenancy::moves::machine::{Ctx, Outcome, StepError};

pub(super) async fn cut_over(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    let deps = ctx.deps;
    ctx.hold(m).await?;
    deps.replicator
        .teardown(&m.to, ReplicationSide::Destination, m.id)
        .await?;
    ctx.hold(m).await?;
    deps.mover.advance_sequences(&m.from, &m.to).await?;
    switch(ctx, m).await?;
    resume_claims(ctx, m).await?;
    Ok(Outcome::To(StepChange::to(MoveStep::PostVerifying)))
}

pub(super) async fn post_verify(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    ctx.hold(m).await?;
    ctx.deps
        .replicator
        .teardown(&m.from, ReplicationSide::Source, m.id)
        .await?;
    let retention = ctx.settings.source_retention;
    Ok(Outcome::To(StepChange {
        run_after: Some(ctx.now() + retention),
        ..StepChange::to(MoveStep::CleanupPending)
    }))
}
