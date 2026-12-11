//! `planned`, `preparing` and `syncing` of an online move (L2, L3, L7, L9, L13, L14, L17): the
//! start checks again, the move recorded on both shards with the publication checked against
//! the manifest and the subscription created, and every table copied to `ready`.

use super::{Replication, unhealthy, unreachable};
use crate::ports::tenant_moves::{MoveMode, MoveStep, StepChange, TenantMove};
use crate::ports::tenant_replicator::{ReplicatedMove, ReplicationProgress};
use crate::tenancy::moves::estimate::{self, Plan};
use crate::tenancy::moves::machine::{Ctx, Outcome, StepError};

/// `planned`: the fenced move's checks (without its budget), the prerequisites probe, the WAL
/// estimate unless `--force` (L10, [`super::wal_over_budget`]), and the concurrency limits
/// (L14): a move over a limit waits, deferred, for the older moves.
pub(super) async fn planned(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    let plan = Plan {
        tenant: m.tenant,
        from: &m.from,
        to: &m.to,
        epoch: m.from_epoch,
        force: true,
    };
    let estimate = match estimate::check(ctx.deps, ctx.settings, &plan).await {
        Ok(estimate) => estimate,
        Err(err) => return Ok(Outcome::abort(err.detail().to_owned())),
    };
    let report = ctx.deps.replicator.probe(&m.from, &m.to).await?;
    if !report.ready() {
        return Ok(Outcome::abort(format!(
            "the online move's prerequisites are missing: {}",
            report.describe_missing()
        )));
    }
    let online = &ctx.settings.online;
    if let Some(reason) = super::wal_over_budget(&report, estimate, online, m.force) {
        return Ok(Outcome::abort(reason));
    }
    if over_limit(ctx, m).await? {
        return Ok(Outcome::Defer(ctx.settings.online.recheck));
    }
    Ok(Outcome::To(StepChange::to(MoveStep::Preparing)))
}

/// Whether older online moves already use the source's or the destination's share
/// (`move.online.max_per_source_shard`, `max_per_destination_shard`). A move counts from
/// `preparing` until it reaches `post_verifying`, whose first action tears its source side
/// down (pass 3, which may last `post_verify_timeout_seconds`, decodes no WAL); one still
/// `planned` counts when it is older, so two waiting moves start in order.
async fn over_limit(ctx: &Ctx<'_>, m: &TenantMove) -> Result<bool, StepError> {
    let running = ctx.deps.store.running().await?;
    let ahead: Vec<&TenantMove> = running
        .iter()
        .filter(|o| o.id != m.id && o.mode == MoveMode::Online && !o.step.is_finished())
        .filter(|o| {
            let replicating = o.step > MoveStep::Planned && o.step < MoveStep::PostVerifying;
            let older = (o.started_at, o.id) < (m.started_at, m.id);
            replicating || (o.step == MoveStep::Planned && older)
        })
        .collect();
    let count = |pick: &dyn Fn(&TenantMove) -> bool| {
        u32::try_from(ahead.iter().filter(|o| pick(o)).count()).unwrap_or(u32::MAX)
    };
    let online = &ctx.settings.online;
    let from = count(&|o| o.from == m.from);
    let to = count(&|o| o.to == m.to);
    Ok(from >= online.max_per_source_shard || to >= online.max_per_destination_shard)
}

/// `preparing`: the destination `importing` at the next epoch (as the fenced move), then the
/// publication and the subscription (refused, 409, when the destination holds a row of the
/// tenant or the publication differs from the manifest: the move aborts).
pub(super) async fn prepare(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    let lease = ctx.lease(m);
    let begun = ctx
        .deps
        .control
        .begin_import(&m.to, m.tenant, m.to_epoch(), &lease)
        .await;
    lease.check(begun)?;
    ctx.hold(m).await?;
    let started = ctx.deps.replicator.start(&ReplicatedMove::of(m)).await?;
    let state = Replication {
        name: Some(started.name),
        subscription_oid: Some(started.subscription_oid),
        since: Some(ctx.now().unix_timestamp()),
        ..Replication::of(m)
    };
    Ok(Outcome::To(StepChange {
        replication: Some(state.to_value()),
        ..StepChange::to(MoveStep::Syncing)
    }))
}

/// `syncing`: deferred until every table is `ready`. A table sync that a worker error
/// stopped is restarted up to [`MAX_SYNC_RESTARTS`] times ([`restart_sync`]); any other
/// replication failure aborts, and so does a shard unreachable past
/// `move.online.max_sync_hours` ([`unreachable`]).
pub(super) async fn syncing(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    let rm = ReplicatedMove::of(m);
    let progress = match ctx.deps.replicator.progress(&rm).await {
        Ok(progress) => progress,
        Err(err) => return unreachable(ctx, m, err),
    };
    // The errors of a stopped sync are the restart's to judge; every other check holds.
    let stopped = sync_stopped(&progress);
    let checked = ReplicationProgress {
        sync_errors: if stopped { 0 } else { progress.sync_errors },
        ..progress.clone()
    };
    if let Some(reason) = unhealthy(ctx, m, &checked) {
        return Ok(Outcome::abort(reason));
    }
    if stopped {
        return restart_sync(ctx, m, &rm, &progress).await;
    }
    if progress.all_ready() {
        return Ok(Outcome::To(StepChange::to(MoveStep::CatchingUp)));
    }
    Ok(Outcome::Defer(ctx.settings.online.recheck))
}

/// How often `syncing` restarts a stopped table sync before the move aborts (L10). A
/// subscriber that crashed mid-sync costs one or two restarts (a table-sync worker meets its
/// own slot left from before the crash and stops); an error that every attempt meets (a row
/// the destination already holds, a missing privilege) uses them up within a few rechecks.
pub(super) const MAX_SYNC_RESTARTS: u32 = 5;

/// A worker error stopped the sync: `disable_on_error` disabled the subscription before every
/// table was `ready`, without an apply error (which aborts). Nothing else disables it while
/// the move syncs.
fn sync_stopped(progress: &ReplicationProgress) -> bool {
    !progress.enabled && !progress.all_ready() && progress.apply_errors == 0
}

/// Restarts a stopped table sync (L10): the replicator drops the table-sync slots the stopped
/// workers left on the source and enables the subscription, whose workers copy the unfinished
/// tables again. The restart and the error count at that moment are recorded, so the errors
/// retried never count as failures later; past [`MAX_SYNC_RESTARTS`] the move aborts.
async fn restart_sync(
    ctx: &Ctx<'_>,
    m: &TenantMove,
    rm: &ReplicatedMove,
    progress: &ReplicationProgress,
) -> Result<Outcome, StepError> {
    let mut state = Replication::of(m);
    if state.sync_restarts >= MAX_SYNC_RESTARTS {
        return Ok(Outcome::abort(format!(
            "replication failed: the table sync stopped on an error again after \
             {MAX_SYNC_RESTARTS} restarts ({} sync errors)",
            progress.sync_errors
        )));
    }
    if let Err(err) = ctx.deps.replicator.enable(rm).await {
        return unreachable(ctx, m, err);
    }
    state.sync_restarts += 1;
    state.excused_sync_errors = progress.sync_errors;
    tracing::warn!(move_id = %m.id, tenant = %m.tenant, sync_errors = progress.sync_errors, restarts = state.sync_restarts, "a table sync of the online move stopped on an error; restarted it");
    Ok(Outcome::To(StepChange {
        replication: Some(state.to_value()),
        ..StepChange::default()
    }))
}
