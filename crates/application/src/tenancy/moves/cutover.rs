//! `cutting_over` and `cleanup_pending` (T16, T18).
//!
//! Cut-over makes the destination own the tenant before anything routes there, and stops the
//! source from owning it last, so no moment exists in which both shards accept the tenant's
//! writes:
//!
//! 1. destination `importing` → `active` at the new epoch, with the audited `tenant.moved`
//!    event appended in the same transaction (chained after every copied entry);
//! 2. catalog placement → the destination, new epoch, `active` (notifies every node);
//! 3. source `fenced` → `departed`.
//!
//! Each write is idempotent, and the step repeats until all three are recorded; from here a
//! move cannot abort, only be followed by a move back. The source's rows then wait, inert
//! behind the gate, for `move.source_retention_hours`; `tenants.departed_purge` (W2-MOVE-COPY)
//! deletes them, never touching blob storage. The move is `done` once the retention passed.

use rustdrive_domain::shard::PlacementState;

use super::machine::{Ctx, Outcome, StepError};
use crate::ports::shard_move_control::MovedFacts;
use crate::ports::tenant_moves::{MoveStep, StepChange, TenantMove};

pub(super) async fn cut_over(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    switch(ctx, m).await?;
    let retention = ctx.settings.source_retention;
    Ok(Outcome::To(StepChange {
        run_after: Some(ctx.now() + retention),
        ..StepChange::to(MoveStep::CleanupPending)
    }))
}

/// The three writes of cut-over (shared with the online move's `cutting_over`).
pub(super) async fn switch(ctx: &Ctx<'_>, m: &TenantMove) -> Result<(), StepError> {
    let deps = ctx.deps;
    let facts = MovedFacts {
        from: m.from.clone(),
        to: m.to.clone(),
        epoch: m.to_epoch(),
    };
    let lease = ctx.lease(m);
    lease.check(deps.control.activate(&m.to, m.tenant, &facts, &lease).await)?;
    ctx.set_placement(m, &m.to, m.to_epoch(), PlacementState::Active)
        .await?;
    let lease = ctx.lease(m);
    let departed = deps
        .control
        .depart(&m.from, m.tenant, m.from_epoch, &lease)
        .await;
    lease.check(departed)
}

/// `done` once the source retention has passed; until then the move rests (it is not
/// claimable before `run_after`).
pub(super) fn cleanup(ctx: &Ctx<'_>, m: &TenantMove) -> Outcome {
    match m.run_after {
        Some(due) if ctx.now() < due => Outcome::Rest,
        _ => Outcome::To(StepChange::to(MoveStep::Done)),
    }
}
