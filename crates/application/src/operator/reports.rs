//! `GET /v1/operator/usage` and `/jobs`: cross-shard reports with partial results (K12). A
//! shard that does not answer is named in `shards_failed` and left out of every total.

use super::types::{JobsReport, ShardJobs, ShardUsage, TopTenant, UsageReport};
use super::{OperatorContext, OperatorServices, shards_failed, undetermined};
use crate::error::AppError;
use crate::tenancy::reports::{PartialReport, TenantUsage};

/// The most tenants `top` may ask for.
pub const MAX_TOP: u16 = 100;

/// Storage per shard, and the `top` (1–100) largest tenants by bytes across shards.
pub async fn usage(
    s: &OperatorServices,
    _op: &OperatorContext,
    top: u16,
) -> Result<UsageReport, AppError> {
    let top = top.clamp(1, MAX_TOP);
    let load = async {
        let registered = s.directory.shards().await.map_err(undetermined)?;
        let report = s.ask_all(|r| async move { r.usage().await }).await;
        let unserved = s.unserved(&registered);
        Ok(UsageReport {
            generated_at: s.clock.now(),
            shards: per_shard(&report),
            top: largest(&report, usize::from(top)),
            shards_failed: shards_failed(report.failed.iter().chain(&unserved)),
        })
    };
    s.cache.get_or_load(format!("usage|{top}"), load).await
}

/// The job backlog per shard and kind.
pub async fn jobs(s: &OperatorServices, _op: &OperatorContext) -> Result<JobsReport, AppError> {
    let load = async {
        let registered = s.directory.shards().await.map_err(undetermined)?;
        let report = s.ask_all(|r| async move { r.job_backlog().await }).await;
        let unserved = s.unserved(&registered);
        let rows = report
            .answered
            .iter()
            .flat_map(|(shard, rows)| {
                rows.iter().map(|j| ShardJobs {
                    shard: shard.clone(),
                    kind: j.kind.clone(),
                    queued: j.queued,
                    running: j.running,
                    dead: j.dead,
                    oldest_due_seconds: j.oldest_due_seconds,
                })
            })
            .collect();
        Ok(JobsReport {
            generated_at: s.clock.now(),
            rows,
            shards_failed: shards_failed(report.failed.iter().chain(&unserved)),
        })
    };
    s.cache.get_or_load("jobs".to_owned(), load).await
}

fn per_shard(report: &PartialReport<TenantUsage>) -> Vec<ShardUsage> {
    report
        .answered
        .iter()
        .map(|(shard, rows)| ShardUsage {
            shard: shard.clone(),
            bytes: rows.iter().map(|u| u.bytes).sum(),
            blobs: rows.iter().map(|u| u.blobs).sum(),
            tenants: rows.len() as u64,
        })
        .collect()
}

/// The `n` tenants with the most bytes, ties by tenant ID.
fn largest(report: &PartialReport<TenantUsage>, n: usize) -> Vec<TopTenant> {
    let mut all: Vec<TopTenant> = report
        .answered
        .iter()
        .flat_map(|(shard, rows)| {
            rows.iter().map(|u| TopTenant {
                tenant: u.tenant,
                org: u.org.clone(),
                shard: shard.clone(),
                bytes: u.bytes,
                blobs: u.blobs,
                quota_bytes: u.quota_bytes,
                quota: u.quota.clone(),
            })
        })
        .collect();
    all.sort_by(|a, b| b.bytes.cmp(&a.bytes).then(a.tenant.cmp(&b.tenant)));
    all.truncate(n);
    all
}
