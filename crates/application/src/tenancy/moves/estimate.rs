//! `planned` (T16): the checks a move must pass before anything changes, and the fenced-time
//! estimate. [`super::TenantMoves::start`] runs them before recording a move, and the mover
//! runs them again before `preparing`, so a move recorded long ago still meets them.

use rustdrive_domain::TenantId;
use rustdrive_domain::shard::{PlacementEpoch, Residency, ShardId, ShardState};

use super::{MoveDeps, MoveSettings};
use crate::error::AppError;

/// The copy rate the estimate assumes: rows per second through binary `COPY` between two
/// shards, conservative for a cross-server copy of mixed tables (phase 8 W2-MOVE-COPY measures
/// the real rate; the gate's reference run records it in `docs/ops/sharding/moves.md`).
pub const ROWS_PER_SECOND: u64 = 20_000;

/// A move to check.
#[derive(Debug, Clone, Copy)]
pub(super) struct Plan<'a> {
    pub tenant: TenantId,
    pub from: &'a ShardId,
    pub to: &'a ShardId,
    pub epoch: PlacementEpoch,
    pub force: bool,
}

/// The tenant's size and the fenced time of moving it with the fenced copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Estimate {
    /// The tenant's rows in the manifest's tables.
    pub rows: u64,
    /// The estimated fenced time in seconds ([`fenced_seconds`]).
    pub seconds: u64,
}

impl Estimate {
    /// The fenced copy (or a full verification) would take less than a second.
    pub fn under_a_second(self) -> bool {
        self.rows.saturating_mul(3) < ROWS_PER_SECOND
    }
}

/// Checks `plan` and returns its estimate. 400 for a move to the tenant's own shard; 503
/// `unavailable` when this build cannot copy a tenant (an empty manifest); 409 naming the
/// failed check otherwise.
pub(super) async fn check(
    deps: &MoveDeps,
    settings: &MoveSettings,
    plan: &Plan<'_>,
) -> Result<Estimate, AppError> {
    if plan.from == plan.to {
        return Err(AppError::invalid("the tenant already lives on that shard"));
    }
    let tables = deps.mover.tables();
    if tables.is_empty() {
        // A build without the copy adapter: refuse before anything is fenced.
        return Err(AppError::unavailable(
            "the tenant copy is not available in this build",
        ));
    }
    check_shards(deps, plan).await?;
    check_residency(deps, plan).await?;
    check_destination(deps, plan).await?;
    let rows = deps
        .control
        .row_count(plan.from, plan.tenant, &tables)
        .await?;
    let estimate = fenced_seconds(rows);
    let budget = settings.max_fenced.as_secs();
    if estimate > budget && !plan.force {
        return Err(AppError::conflict(format!(
            "the estimated fenced time ({estimate} s for {rows} rows) exceeds \
             move.max_fenced_seconds ({budget} s); move with --force in a maintenance window"
        )));
    }
    Ok(Estimate {
        rows,
        seconds: estimate,
    })
}

/// The estimated fenced time of copying and verifying `rows` rows: each row is copied once
/// and read twice by the verification.
pub(super) fn fenced_seconds(rows: u64) -> u64 {
    rows.saturating_mul(3).div_ceil(ROWS_PER_SECOND)
}

/// Both shards registered and `active`, with equal migration sets.
async fn check_shards(deps: &MoveDeps, plan: &Plan<'_>) -> Result<(), AppError> {
    let shards = deps.directory.shards().await?;
    for id in [plan.from, plan.to] {
        let state = shards.iter().find(|s| &s.id == id).map(|s| s.state);
        if state != Some(ShardState::Active) {
            return Err(AppError::conflict(format!(
                "shard {id} is not an active shard of the catalog"
            )));
        }
    }
    let source = deps.control.migrations(plan.from).await?;
    let destination = deps.control.migrations(plan.to).await?;
    if source != destination {
        let differ: Vec<_> = source.symmetric_difference(&destination).collect();
        return Err(AppError::conflict(format!(
            "shards {} and {} have different migrations ({differ:?}); run `rustdrive migrate`",
            plan.from, plan.to
        )));
    }
    Ok(())
}

/// The tenant `active` on the source at the placement's epoch.
async fn check_residency(deps: &MoveDeps, plan: &Plan<'_>) -> Result<(), AppError> {
    match deps.control.residency(plan.from, plan.tenant).await? {
        Some((Residency::Active, epoch)) if epoch == plan.epoch => Ok(()),
        found => Err(AppError::conflict(format!(
            "the tenant is not active on shard {} at epoch {} (found {found:?})",
            plan.from, plan.epoch.0
        ))),
    }
}

/// The destination may receive the tenant: a shard it left within the source retention keeps
/// its rows there (and the departed audit chain) until then, and the copy would be refused
/// after the fence.
async fn check_destination(deps: &MoveDeps, plan: &Plan<'_>) -> Result<(), AppError> {
    if deps.mover.may_receive(plan.to, plan.tenant).await? {
        return Ok(());
    }
    Err(AppError::conflict(format!(
        "the tenant left shard {} less than move.source_retention_hours ago; its rows there \
         are kept until then, so it cannot move back yet",
        plan.to
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_estimate_rounds_up() {
        assert_eq!(fenced_seconds(0), 0);
        assert_eq!(fenced_seconds(1), 1);
        assert_eq!(fenced_seconds(ROWS_PER_SECOND), 3);
        assert_eq!(fenced_seconds(u64::MAX), u64::MAX / ROWS_PER_SECOND + 1);
    }

    #[test]
    fn under_a_second_means_the_full_check_fits() {
        let estimate = |rows| Estimate {
            rows,
            seconds: fenced_seconds(rows),
        };
        assert!(estimate(0).under_a_second());
        assert!(estimate(ROWS_PER_SECOND / 3 - 1).under_a_second());
        assert!(!estimate(ROWS_PER_SECOND / 3 + 1).under_a_second());
    }
}
