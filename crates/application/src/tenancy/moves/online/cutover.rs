//! `cutting_over` of an online move (L6, L11, L15).
//!
//! Cut-over first drops the destination's side of the replication (the subscription,
//! detached from its slot, and the applied-key log), so no apply can follow; then it advances
//! the destination's sequences past every replicated value (sequences are not replicated).
//! A move verified incrementally then exports a snapshot of the destination, still
//! `importing` and written by nobody, for verification pass 3, and records it; only then does
//! it run the fenced move's cut-over unchanged (destination `active` with `tenant.moved`,
//! placement on the destination at the new epoch, source `departed`) and clear the source's
//! claims pause. Like the fenced cut-over it repeats until every write is recorded and cannot
//! abort; a repeat finds the snapshot recorded and does not export another (a snapshot
//! exported by a process that stopped is gone, and pass 3 records `incomplete`).
//!
//! `post_verifying` (pass 3, the source's side dropped) is [`super::post_verify`].

use super::post_verify::Snapshot;
use super::{Replication, resume_claims};
use crate::ports::tenant_moves::{MoveStep, StepChange, TenantMove, VerifyMode};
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
    let mut state = Replication::of(m);
    if m.verify_mode == VerifyMode::Incremental && state.snapshot.is_none() {
        ctx.hold(m).await?;
        let hold_for = ctx.settings.online.post_verify_timeout;
        // Pass 3's deadline counts from before the export, so it ends before the adapter
        // drops the snapshot and the timeout is what pass 3 reports.
        let at = ctx.now().unix_timestamp();
        let name = deps.verifier.export_snapshot(&m.to, m.id, hold_for).await?;
        state.snapshot = Some(Snapshot { name, at });
        // Recorded before the destination becomes active; the step then runs again.
        return Ok(Outcome::To(StepChange {
            replication: Some(state.to_value()),
            ..StepChange::default()
        }));
    }
    switch(ctx, m).await?;
    resume_claims(ctx, m).await?;
    Ok(Outcome::To(StepChange::to(MoveStep::PostVerifying)))
}
