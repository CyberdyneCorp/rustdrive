//! `planned`, `preparing` and `syncing` of an online move (L2, L3, L7, L9, L13, L14, L17): the
//! start checks again, the move recorded on both shards with the publication checked against
//! the manifest and the subscription created, and every table copied to `ready`.

use std::time::Duration;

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
/// stopped is restarted up to [`MAX_SYNC_RESTARTS`] times ([`restart_sync`]); a copied table
/// whose table-sync slot stays gone ([`slotless`]), any other replication failure, and a
/// shard unreachable past `move.online.max_sync_hours` ([`unreachable`]) abort.
///
/// Sync errors are judged by the restarts here, not counted: with `disable_on_error` every
/// sync error stops the sync, and PostgreSQL commits the disable before the stopped worker's
/// error count reaches the statistics, so a count read with the disable may still grow. The
/// count when every table is `ready` is recorded ([`Replication::excused_sync_errors`]); only
/// errors beyond it fail a later step.
pub(super) async fn syncing(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    let rm = ReplicatedMove::of(m);
    let progress = match ctx.deps.replicator.progress(&rm).await {
        Ok(progress) => progress,
        Err(err) => return unreachable(ctx, m, err),
    };
    let checked = ReplicationProgress {
        sync_errors: 0,
        ..progress.clone()
    };
    if let Some(reason) = unhealthy(ctx, m, &checked) {
        return Ok(Outcome::abort(reason));
    }
    if sync_stopped(&progress) {
        return restart_sync(ctx, m, &rm, &progress).await;
    }
    if let Some(outcome) = slotless(ctx, m, &progress) {
        return Ok(outcome);
    }
    if progress.all_ready() {
        let state = Replication {
            excused_sync_errors: progress.sync_errors,
            ..Replication::of(m)
        };
        return Ok(Outcome::To(StepChange {
            replication: Some(state.to_value()),
            ..StepChange::to(MoveStep::CatchingUp)
        }));
    }
    Ok(Outcome::Defer(ctx.settings.online.recheck))
}

/// How often `syncing` restarts a stopped table sync before the move aborts (L10). A
/// subscriber that crashed mid-sync costs one or two restarts (a table-sync worker meets its
/// own slot left from before the crash and stops); an error that every attempt meets (a row
/// the destination already holds, a missing privilege) uses them up within a few rechecks.
/// A restart while a stopped worker's walsender still holds a table-sync slot is not counted.
pub(super) const MAX_SYNC_RESTARTS: u32 = 5;

/// Rechecks a copied table may lack its table-sync slot before the move aborts ([`slotless`]).
pub(super) const SLOTLESS_RECHECKS: u32 = 3;

/// The least time a copied table may lack its table-sync slot before the move aborts, however
/// short the recheck: a mover resumed right after another died rechecks at once, so a brief
/// gap seen twice in a row must not abort the move. A table really stuck stays so until
/// `max_sync_hours`, so waiting this long costs nothing.
pub(super) const SLOTLESS_MIN_GRACE: Duration = Duration::from_secs(30);

/// How long a copied table may lack its table-sync slot before the move aborts.
pub(super) fn slotless_grace(recheck: Duration) -> Duration {
    (recheck * SLOTLESS_RECHECKS).max(SLOTLESS_MIN_GRACE)
}

/// A worker error stopped the sync: `disable_on_error` disabled the subscription before every
/// table was `ready`, without an apply error (which aborts). Nothing else disables it while
/// the move syncs.
fn sync_stopped(progress: &ReplicationProgress) -> bool {
    !progress.enabled && !progress.all_ready() && progress.apply_errors == 0
}

/// Restarts a stopped table sync (L10): the replicator releases and drops the table-sync
/// slots the stopped workers left on the source and enables the subscription, whose workers
/// copy the unfinished tables again. Each restart is recorded; past [`MAX_SYNC_RESTARTS`] the
/// move aborts. A restart while a walsender still holds a table-sync slot is not counted: the
/// stopped worker's walsender has not exited yet (a subscriber lost without a TCP reset keeps
/// it until `wal_sender_timeout`), which is no failure of the sync, and `enable` terminates
/// it.
async fn restart_sync(
    ctx: &Ctx<'_>,
    m: &TenantMove,
    rm: &ReplicatedMove,
    progress: &ReplicationProgress,
) -> Result<Outcome, StepError> {
    let mut state = Replication::of(m);
    let counted = !progress.sync_slot_held();
    if counted && state.sync_restarts >= MAX_SYNC_RESTARTS {
        return Ok(Outcome::abort(format!(
            "replication failed: the table sync stopped on an error again after \
             {MAX_SYNC_RESTARTS} restarts ({} sync errors)",
            progress.sync_errors
        )));
    }
    if let Err(err) = ctx.deps.replicator.enable(rm).await {
        return unreachable(ctx, m, err);
    }
    if counted {
        state.sync_restarts += 1;
    }
    tracing::warn!(move_id = %m.id, tenant = %m.tenant, sync_errors = progress.sync_errors, restarts = state.sync_restarts, counted, "a table sync of the online move stopped on an error; restarted it");
    Ok(Outcome::To(StepChange {
        replication: Some(state.to_value()),
        ..StepChange::default()
    }))
}

/// A copied table (`finished`) of the enabled subscription whose table-sync slot is gone on
/// the source (L10): its worker can never resume streaming, and PostgreSQL neither retries
/// that nor counts an error, so the sync would wait silently until `max_sync_hours`. A
/// subscriber crash after a worker dropped its slot and before the worker's `syncdone`
/// committed locally leaves it. A worker that finishes normally shows it for the few
/// milliseconds between the two, so the move records since when it lasts
/// ([`Replication::slotless_since`]) and aborts once it lasted [`slotless_grace`]: at least
/// [`SLOTLESS_RECHECKS`] rechecks and [`SLOTLESS_MIN_GRACE`]. `None` lets `syncing` go on.
fn slotless(ctx: &Ctx<'_>, m: &TenantMove, progress: &ReplicationProgress) -> Option<Outcome> {
    let tables = if progress.enabled {
        progress.copied_without_slot()
    } else {
        Vec::new()
    };
    let mut state = Replication::of(m);
    let now = ctx.now().unix_timestamp();
    state.slotless_since = match (tables.is_empty(), state.slotless_since) {
        (true, None) => return None,
        (true, Some(_)) => None,
        (false, None) => Some(now),
        (false, Some(since)) => {
            let lasted = u64::try_from(now.saturating_sub(since)).unwrap_or(0);
            if lasted < slotless_grace(ctx.settings.online.recheck).as_secs() {
                return None;
            }
            return Some(Outcome::abort(format!(
                "replication failed: the table-sync slot of the copied table(s) {} has been \
                 gone on the source for {lasted} s, so their sync cannot resume",
                tables.join(", ")
            )));
        }
    };
    Some(Outcome::To(StepChange {
        replication: Some(state.to_value()),
        ..StepChange::default()
    }))
}
