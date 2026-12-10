//! `quiescing` of an online move (L16): job claims of the tenant paused on the source
//! (`tenant_residency.claims_paused_at`) until no job of the tenant runs, so the drain under
//! the fence never waits for an IPFS pin, an Arweave upload or a virus scan. Reads, writes and
//! enqueues go on. Jobs still running after `move.drain_timeout_seconds` resume the claims and
//! send the move back to `catching_up` once; the second time the move aborts.

use super::Replication;
use crate::ports::tenant_moves::{MoveStep, StepChange, TenantMove};
use crate::tenancy::moves::machine::{Ctx, Outcome, StepError};

pub(super) async fn quiesce(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    let control = &ctx.deps.control;
    ctx.hold(m).await?;
    control.pause_claims(&m.from, m.tenant, true).await?;
    let status = control.drain_status(&m.from, m.tenant).await?;
    if status.running_jobs == 0 {
        return Ok(Outcome::To(StepChange::to(MoveStep::Fencing)));
    }
    let timeout = ctx.settings.drain_timeout;
    if ctx.now() - m.step_started_at < timeout {
        return Ok(Outcome::Wait(ctx.settings.poll));
    }
    super::resume_claims(ctx, m).await?;
    let mut state = Replication::of(m);
    if state.quiesce_retried {
        return Ok(Outcome::abort(format!(
            "{} jobs of the tenant still ran after move.drain_timeout_seconds ({} s), twice",
            status.running_jobs,
            timeout.as_secs()
        )));
    }
    state.quiesce_retried = true;
    Ok(Outcome::To(StepChange {
        replication: Some(state.to_value()),
        ..StepChange::to(MoveStep::CatchingUp)
    }))
}
