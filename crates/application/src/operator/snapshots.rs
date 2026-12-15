//! `GET /v1/operator/usage/snapshots` (quotas Q15, Q17): every tenant's daily usage
//! snapshots, with the physical bytes, read from each tenant's shard under the partial-results
//! rule. Pages go by tenant: one page holds every day of the range of up to `page.limit`
//! placements, so a tenant's days never straddle two pages.

use rustdrive_domain::OrgId;
use rustdrive_domain::shard::ShardId;
use time::{Date, Duration};

use super::tenants::{by_shard, placements};
use super::types::{SnapshotPage, SnapshotView};
use super::{OperatorContext, OperatorServices, shards_failed, undetermined};
use crate::error::AppError;
use crate::ports::operator_catalog::PlacementFilter;
use crate::ports::page::{Page, PageRequest};
use crate::tenancy::reports::{PartialReport, UsageSnapshotRow};

/// The longest range one request reads, in days.
pub const MAX_SNAPSHOT_DAYS: i64 = 400;
/// The range when `from` is absent: this many days up to `to`.
pub const DEFAULT_SNAPSHOT_DAYS: i64 = 30;

/// Which snapshots: one organization or every tenant, over a range of UTC days.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotQuery {
    pub org: Option<OrgId>,
    /// Default: [`DEFAULT_SNAPSHOT_DAYS`] days before `to`.
    pub from: Option<Date>,
    /// Default: yesterday (UTC).
    pub to: Option<Date>,
}

/// The range `query` names, defaults applied: 400 `invalid_request` when `from` is after `to`
/// or the range is longer than [`MAX_SNAPSHOT_DAYS`].
pub fn snapshot_range(query: &SnapshotQuery, today: Date) -> Result<(Date, Date), AppError> {
    let yesterday = today.previous_day().unwrap_or(today);
    let to = query.to.unwrap_or(yesterday);
    let from = query.from.unwrap_or_else(|| {
        to.checked_sub(Duration::days(DEFAULT_SNAPSHOT_DAYS - 1))
            .unwrap_or(to)
    });
    if from > to {
        return Err(AppError::invalid("from is after to"));
    }
    if (to - from).whole_days() >= MAX_SNAPSHOT_DAYS {
        return Err(AppError::invalid(format!(
            "the range is at most {MAX_SNAPSHOT_DAYS} days"
        )));
    }
    Ok((from, to))
}

/// The snapshots of `query`'s organization (404 when it has no placement, as for
/// [`super::tenant`]), or of one page of placements.
pub async fn usage_snapshots(
    s: &OperatorServices,
    op: &OperatorContext,
    query: &SnapshotQuery,
    page: &PageRequest,
) -> Result<SnapshotPage, AppError> {
    let (from, to) = snapshot_range(query, s.clock.now().date())?;
    let key = format!(
        "snapshots|{:?}|{from}|{to}|{}|{:?}",
        query.org, page.limit, page.after
    );
    s.cache
        .get_or_load(key, load(s, op, query.org.as_ref(), (from, to), page))
        .await
}

async fn load(
    s: &OperatorServices,
    op: &OperatorContext,
    org: Option<&OrgId>,
    (from, to): (Date, Date),
    page: &PageRequest,
) -> Result<SnapshotPage, AppError> {
    let found = match org {
        Some(org) => {
            let found = s.directory.by_org(org).await.map_err(undetermined)?;
            Page::last(vec![found.ok_or_else(AppError::not_found)?])
        }
        None => placements(s, op, &PlacementFilter::default(), page).await?,
    };
    let report = s
        .ask_each(by_shard(&found.items), |reports, tenants| async move {
            reports.usage_snapshots_of(&tenants, from, to).await
        })
        .await;
    Ok(SnapshotPage {
        generated_at: s.clock.now(),
        rows: views(&report),
        next: found.next,
        shards_failed: shards_failed(&report.failed),
    })
}

/// Every answered row with its shard, by organization then day.
fn views(report: &PartialReport<UsageSnapshotRow>) -> Vec<SnapshotView> {
    let mut rows: Vec<SnapshotView> = report
        .answered
        .iter()
        .flat_map(|(shard, rows)| rows.iter().map(|r| view(shard, r)))
        .collect();
    rows.sort_by(|a, b| (&a.org, a.day).cmp(&(&b.org, b.day)));
    rows
}

fn view(shard: &ShardId, r: &UsageSnapshotRow) -> SnapshotView {
    SnapshotView {
        tenant: r.tenant,
        org: r.org.clone(),
        shard: shard.clone(),
        day: r.day,
        logical_bytes: r.logical_bytes,
        peak_bytes: r.peak_bytes,
        reserved_bytes: r.reserved_bytes,
        physical_bytes: r.physical_bytes,
        versions: r.versions,
        plan: r.plan.clone(),
        limit_bytes: r.limit_bytes,
        taken_at: r.taken_at,
    }
}
