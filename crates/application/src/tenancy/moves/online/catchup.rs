//! `catching_up` of an online move (L7, L8, L15, L16): the destination's applied-key log turned
//! on, the replication's health checked, verification pass 1 ([`super::pass1`]) walked chunk by chunk (each part recorded), then
//! the lag under `move.online.fence_max_lag_bytes` and `fence_max_lag_ms` for
//! `fence_stable_samples` consecutive samples. A lag over either limit never fences: the move
//! is deferred and samples again later. The tenant writes normally meanwhile; a shard that
//! cannot be reached defers the move too, until `move.online.max_sync_hours`
//! ([`super::unreachable`]).

use std::time::Duration;

use super::{pass1, unhealthy, unreachable};
use crate::ports::tenant_moves::{MoveStep, StepChange, TenantMove};
use crate::ports::tenant_replicator::{ReplicatedMove, ReplicationProgress};
use crate::tenancy::moves::machine::{Ctx, Outcome, StepError};

pub(super) async fn catch_up(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    match sample(ctx, m).await {
        Err(StepError::Failed(err)) => unreachable(ctx, m, err),
        other => other,
    }
}

/// Tracking on, a health check, the next part of pass 1, then up to `fence_stable_samples`
/// lag samples. The health check comes first, so a long pass 1 (or a settled difference that
/// defers the fence) never keeps a failed or WAL-hungry replication alive.
async fn sample(ctx: &Ctx<'_>, m: &TenantMove) -> Result<Outcome, StepError> {
    let rm = ReplicatedMove::of(m);
    ctx.hold(m).await?;
    ctx.deps.replicator.start_tracking(&rm).await?;
    if let Err(outcome) = healthy(ctx, m, &rm).await? {
        return Ok(outcome);
    }
    if let Some(outcome) = pass1::advance(ctx, m).await? {
        return Ok(outcome);
    }
    let online = &ctx.settings.online;
    for sample in 0..online.fence_stable_samples.max(1) {
        if sample > 0 {
            tokio::time::sleep(online.sample_interval).await;
        }
        let progress = match healthy(ctx, m, &rm).await? {
            Ok(progress) => progress,
            Err(outcome) => return Ok(outcome),
        };
        if !within_limits(&progress, online.fence_max_lag_bytes, online.fence_max_lag) {
            return Ok(Outcome::Defer(online.recheck));
        }
    }
    Ok(Outcome::To(StepChange::to(MoveStep::Quiescing)))
}

/// The replication's progress, or the outcome when it is not healthy: an abort ([`unhealthy`])
/// or, for a subscription left disabled by an unfence that did not finish, re-enabled and
/// deferred to sample again later.
async fn healthy(
    ctx: &Ctx<'_>,
    m: &TenantMove,
    rm: &ReplicatedMove,
) -> Result<Result<ReplicationProgress, Outcome>, StepError> {
    let replicator = &ctx.deps.replicator;
    let progress = replicator.progress(rm).await?;
    if let Some(reason) = unhealthy(ctx, m, &progress) {
        return Ok(Err(Outcome::abort(reason)));
    }
    if !progress.enabled {
        replicator.enable(rm).await?;
        return Ok(Err(Outcome::Defer(ctx.settings.online.recheck)));
    }
    Ok(Ok(progress))
}

/// The lag is within both limits. The walsender reports no `flush_lag` once it is idle and
/// caught up, so a missing one counts as none; the byte lag is always known.
fn within_limits(progress: &ReplicationProgress, max_bytes: u64, max_lag: Duration) -> bool {
    progress.lag_bytes <= max_bytes && progress.lag.is_none_or(|lag| lag <= max_lag)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_limits_must_hold() {
        let progress = |lag_bytes, lag| ReplicationProgress {
            lag_bytes,
            lag,
            ..ReplicationProgress::default()
        };
        let ms = Duration::from_millis;
        assert!(within_limits(&progress(10, Some(ms(500))), 10, ms(500)));
        assert!(within_limits(&progress(0, None), 10, ms(500)), "idle");
        assert!(!within_limits(&progress(11, Some(ms(1))), 10, ms(500)));
        assert!(!within_limits(&progress(0, Some(ms(501))), 10, ms(500)));
    }
}
