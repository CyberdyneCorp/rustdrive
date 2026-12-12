//! `GET /v1/operator/overview`: the installation at a glance (K12).

use rustdrive_domain::shard::{PlacementState, Shard, ShardState};

use super::shards::probe_all;
use super::types::{
    AuditTotals, JobTotals, MoveCounts, NodeFigures, Overview, ShardCounts, TenantCounts,
    UsageTotals,
};
use super::{OperatorContext, OperatorServices, shards_failed, undetermined};
use crate::error::AppError;
use crate::metrics;
use crate::tenancy::reports::{AuditState, JobBacklog, PartialReport, TenantUsage};

/// Shards, tenants and unfinished moves from the catalog; job backlog, audit failures and
/// storage summed over the shards that answer; and the answering node's figures.
pub async fn overview(s: &OperatorServices, _op: &OperatorContext) -> Result<Overview, AppError> {
    s.cache.get_or_load("overview".to_owned(), load(s)).await
}

async fn load(s: &OperatorServices) -> Result<Overview, AppError> {
    let (registered, placements, unfinished) = futures::try_join!(
        s.directory.shards(),
        s.catalog.placement_counts(),
        s.catalog.unfinished_by_step(),
    )
    .map_err(undetermined)?;
    let (jobs, audit, usage, ready) = futures::join!(
        s.ask_all(|r| async move { r.job_backlog().await }),
        s.ask_all(|r| async move { r.audit_states().await }),
        s.ask_all(|r| async move { r.usage().await }),
        probe_all(s),
    );
    let unserved = s.unserved(&registered);
    let failed = jobs
        .failed
        .iter()
        .chain(&audit.failed)
        .chain(&usage.failed)
        .chain(&unserved);
    Ok(Overview {
        generated_at: s.clock.now(),
        shards: shard_counts(&registered, ready.values().filter_map(|r| r.0)),
        tenants: TenantCounts {
            provisioning: count(&placements, PlacementState::Provisioning),
            active: count(&placements, PlacementState::Active),
            moving: count(&placements, PlacementState::Moving),
        },
        moves: MoveCounts {
            unfinished: unfinished.values().sum(),
            by_step: unfinished,
        },
        jobs: job_totals(&jobs),
        audit: audit_totals(&audit),
        usage: usage_totals(&usage),
        node: node_figures(s),
        shards_failed: shards_failed(failed),
    })
}

fn count(counts: &std::collections::BTreeMap<PlacementState, u64>, state: PlacementState) -> u64 {
    counts.get(&state).copied().unwrap_or(0)
}

fn shard_counts(registered: &[Shard], ready: impl Iterator<Item = bool>) -> ShardCounts {
    let mut counts = ShardCounts::default();
    for shard in registered {
        match shard.state {
            ShardState::Active => counts.active += 1,
            ShardState::Draining => counts.draining += 1,
            ShardState::Retired => counts.retired += 1,
        }
    }
    for ok in ready {
        if ok {
            counts.ready += 1;
        } else {
            counts.unready += 1;
        }
    }
    counts
}

fn job_totals(report: &PartialReport<JobBacklog>) -> JobTotals {
    let mut totals = JobTotals::default();
    for row in report.answered.iter().flat_map(|(_, rows)| rows) {
        totals.queued += row.queued;
        totals.running += row.running;
        totals.dead += row.dead;
        totals.oldest_due_seconds = totals.oldest_due_seconds.max(row.oldest_due_seconds);
    }
    totals
}

fn audit_totals(report: &PartialReport<AuditState>) -> AuditTotals {
    let mut totals = AuditTotals::default();
    for row in report.answered.iter().flat_map(|(_, rows)| rows) {
        match row.status.as_deref() {
            Some("failed") => totals.failed += 1,
            None => totals.never_verified += 1,
            Some(_) => {}
        }
    }
    totals
}

fn usage_totals(report: &PartialReport<TenantUsage>) -> UsageTotals {
    let mut totals = UsageTotals::default();
    for row in report.answered.iter().flat_map(|(_, rows)| rows) {
        totals.bytes += row.bytes;
        totals.blobs += row.blobs;
        totals.quota_bytes += row.quota_bytes.unwrap_or(0);
    }
    totals
}

fn node_figures(s: &OperatorServices) -> NodeFigures {
    let (upload_bytes, download_bytes) = metrics::node_transfer_totals();
    NodeFigures {
        version: s.node.version.clone(),
        roles: s.node.roles.clone(),
        started_at: s.node.started_at,
        upload_bytes,
        download_bytes,
    }
}
