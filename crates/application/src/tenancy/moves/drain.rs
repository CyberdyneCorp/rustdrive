//! `draining` (T16): wait until nothing of the fenced tenant still runs on the source before
//! copying it. The fence stopped new writes; what was in flight finishes here: running jobs,
//! audited events the audit writer has not chained, relationship writes the outbox relay has
//! not delivered, and events the webhook dispatcher has not passed (the drain tasks keep
//! working for a fenced tenant, T5). The wait is bounded by `move.drain_timeout_seconds` from
//! the fence; past it the move aborts and the tenant gets its writes back.
//!
//! Pending outbox entries count only when a relay delivers them ([`MoveSettings::outbox_relay`]):
//! without one they would never drain, and the copy carries them over in order instead.
//!
//! [`MoveSettings::outbox_relay`]: super::MoveSettings::outbox_relay

use super::machine::{Ctx, Outcome, StepError};
use crate::ports::tenant_moves::{MoveStep, StepChange, TenantMove};

pub(super) async fn drain(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    ctx.hold(m).await?;
    let mut status = ctx.deps.control.drain_status(&m.from, m.tenant).await?;
    if !ctx.settings.outbox_relay {
        status.pending_outbox = 0;
    }
    if status.is_drained() {
        return Ok(Outcome::To(StepChange::to(MoveStep::Copying)));
    }
    let since = m.fenced_at.unwrap_or(m.step_started_at);
    let waited = ctx.now() - since;
    let timeout = ctx.settings.drain_timeout;
    if waited >= timeout {
        return Ok(Outcome::abort(format!(
            "the drain timed out after {} s: {status}",
            timeout.as_secs()
        )));
    }
    Ok(Outcome::Wait(ctx.settings.poll))
}
