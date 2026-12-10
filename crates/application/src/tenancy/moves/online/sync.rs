//! `planned`, `preparing` and `syncing` of an online move (L2, L3, L7, L9, L13, L14, L17): the
//! start checks again, the move recorded on both shards with the publication checked against
//! the manifest and the subscription created, and every table copied to `ready`.

use super::{Replication, unhealthy, unreachable};
use crate::ports::tenant_moves::{MoveMode, MoveStep, StepChange, TenantMove};
use crate::ports::tenant_replicator::ReplicatedMove;
use crate::tenancy::moves::estimate::{self, Plan};
use crate::tenancy::moves::machine::{Ctx, Outcome, StepError};

/// `planned`: the fenced move's checks (without its budget), the prerequisites probe, and the
/// concurrency limits (L14): a move over a limit waits, deferred, for the older moves.
///
/// Not checked yet: design's WAL estimate (the source's WAL rate times the estimated sync time
/// against `max_retained_wal_fraction` of `max_slot_wal_keep_size`). The port reports no WAL
/// rate; the probe's adapter (W2-LOGICAL) has to measure it first. Until then the sampled
/// retained WAL ([`super::unhealthy`]) aborts such a move during the sync.
pub(super) async fn planned(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    let plan = Plan {
        tenant: m.tenant,
        from: &m.from,
        to: &m.to,
        epoch: m.from_epoch,
        force: true,
    };
    if let Err(err) = estimate::check(ctx.deps, ctx.settings, &plan).await {
        return Ok(Outcome::abort(err.detail().to_owned()));
    }
    let report = ctx.deps.replicator.probe(&m.from, &m.to).await?;
    if !report.ready() {
        return Ok(Outcome::abort(format!(
            "the online move's prerequisites are missing: {}",
            report.describe_missing()
        )));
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

/// `syncing`: deferred until every table is `ready`; aborts on any replication failure, or
/// when a shard stays unreachable past `move.online.max_sync_hours` ([`unreachable`]).
pub(super) async fn syncing(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    let progress = match ctx.deps.replicator.progress(&ReplicatedMove::of(m)).await {
        Ok(progress) => progress,
        Err(err) => return unreachable(ctx, m, err),
    };
    if let Some(reason) = unhealthy(ctx, m, &progress) {
        return Ok(Outcome::abort(reason));
    }
    if progress.all_ready() {
        return Ok(Outcome::To(StepChange::to(MoveStep::CatchingUp)));
    }
    Ok(Outcome::Defer(ctx.settings.online.recheck))
}
