//! Cross-shard operator reports with per-shard timeouts and partial results (phase 8, decision
//! T20).
//!
//! A report asks every shard the same question at once ([`fan_out`]) and yields each shard's
//! answer as soon as it arrives. A shard that fails or does not answer within the timeout
//! ([`SHARD_TIMEOUT`] for the operator commands) becomes a [`ShardFailure`] instead of failing
//! the report, so one shard down never hides the others' tenants. The row types are what the
//! shards answer; none of them is ever shown to a tenant.

use std::future::Future;
use std::time::Duration;

use futures::stream::{FuturesUnordered, Stream, StreamExt};
use rustdrive_domain::shard::{Residency, ShardId};
use rustdrive_domain::{Level, OrgId, PlanName, PlanStatus, TenantId};
use time::{Date, OffsetDateTime};

use crate::error::AppError;

/// How long an operator report waits for one shard.
pub const SHARD_TIMEOUT: Duration = Duration::from_secs(10);

/// A shard that did not answer a report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardFailure {
    pub shard: ShardId,
    /// Why, without connection details: the error's code and detail, or the timeout.
    pub reason: String,
}

/// One shard's answer to a report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShardOutcome<T> {
    Answered { shard: ShardId, rows: Vec<T> },
    Failed(ShardFailure),
}

/// Runs `queries` (one per shard) concurrently, each bounded by `timeout`, and yields each
/// shard's outcome as soon as it is known.
pub fn fan_out<T, F>(
    queries: impl IntoIterator<Item = (ShardId, F)>,
    timeout: Duration,
) -> impl Stream<Item = ShardOutcome<T>>
where
    F: Future<Output = Result<Vec<T>, AppError>>,
{
    queries
        .into_iter()
        .map(|(shard, query)| ask(shard, query, timeout))
        .collect::<FuturesUnordered<_>>()
}

async fn ask<T, F>(shard: ShardId, query: F, timeout: Duration) -> ShardOutcome<T>
where
    F: Future<Output = Result<Vec<T>, AppError>>,
{
    let reason = match tokio::time::timeout(timeout, query).await {
        Ok(Ok(rows)) => return ShardOutcome::Answered { shard, rows },
        Ok(Err(err)) => err.to_string(),
        Err(_) => format!("no answer within {} s", timeout.as_secs()),
    };
    ShardOutcome::Failed(ShardFailure { shard, reason })
}

/// Every shard's rows and the shards that failed, both by shard ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartialReport<T> {
    pub answered: Vec<(ShardId, Vec<T>)>,
    pub failed: Vec<ShardFailure>,
}

impl<T> PartialReport<T> {
    /// Waits for every outcome of `outcomes`.
    pub async fn collect(outcomes: impl Stream<Item = ShardOutcome<T>>) -> Self {
        Self::collect_each(outcomes, |_| {}).await
    }

    /// Waits for every outcome of `outcomes`, handing each to `each` as it arrives (an operator
    /// command prints it at once).
    pub async fn collect_each(
        outcomes: impl Stream<Item = ShardOutcome<T>>,
        mut each: impl FnMut(&ShardOutcome<T>),
    ) -> Self {
        let mut report = Self {
            answered: Vec::new(),
            failed: Vec::new(),
        };
        let mut outcomes = std::pin::pin!(outcomes);
        while let Some(outcome) = outcomes.next().await {
            each(&outcome);
            report.add(outcome);
        }
        report.answered.sort_by(|a, b| a.0.cmp(&b.0));
        report.failed.sort_by(|a, b| a.shard.cmp(&b.shard));
        report
    }

    fn add(&mut self, outcome: ShardOutcome<T>) {
        match outcome {
            ShardOutcome::Answered { shard, rows } => self.answered.push((shard, rows)),
            ShardOutcome::Failed(failure) => self.failed.push(failure),
        }
    }

    /// The IDs of the shards that failed.
    pub fn shards_failed(&self) -> Vec<&ShardId> {
        self.failed.iter().map(|f| &f.shard).collect()
    }
}

/// `report usage`: what one tenant of a shard stores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantUsage {
    pub tenant: TenantId,
    pub org: OrgId,
    /// `active`, or `fenced` while it moves away.
    pub residency: Residency,
    /// Live (not destroyed) blobs and their bytes: the physical, deduplicated figures.
    pub blobs: u64,
    pub bytes: u64,
    /// The effective storage limit (the operator override, else the plan's); `None`:
    /// unlimited.
    pub quota_bytes: Option<u64>,
    /// The logical usage, plan and level (quotas Q15).
    pub quota: QuotaFigures,
}

/// A tenant's quota figures as its shard keeps them (quotas Q9, Q15): what it stores at
/// logical size, its cached plan and how it was resolved, and its level. A tenant without
/// quota rows (created before the quotas release and not yet backfilled) has the defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuotaFigures {
    /// Every stored version at its uploaded size, trash included.
    pub logical_bytes: u64,
    pub plan: Option<PlanName>,
    pub plan_status: Option<PlanStatus>,
    pub level: Level,
}

/// One tenant's daily usage snapshot (`usage_snapshots`, quotas Q17), with the physical bytes
/// only operators see.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageSnapshotRow {
    pub tenant: TenantId,
    pub org: OrgId,
    pub day: Date,
    pub logical_bytes: u64,
    pub peak_bytes: u64,
    pub reserved_bytes: u64,
    pub physical_bytes: u64,
    pub versions: u64,
    /// The day's plan; a stored name that is not a plan name reads as `None`, so no free
    /// text reaches an operator answer (K14).
    pub plan: Option<PlanName>,
    pub limit_bytes: Option<u64>,
    pub taken_at: OffsetDateTime,
}

/// `report jobs`: one job kind's backlog on a shard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobBacklog {
    pub kind: String,
    pub queued: u64,
    pub running: u64,
    pub dead: u64,
    /// How long the oldest due queued job has waited.
    pub oldest_due_seconds: Option<u64>,
}

/// `report audit`: one tenant's audit chain and its last periodic verification (phase 7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditState {
    pub tenant: TenantId,
    pub org: OrgId,
    /// The newest chained entry; `None` before the first.
    pub head_seq: Option<u64>,
    /// The newest entry a passing verification covered; 0 before the first.
    pub verified_seq: u64,
    pub verified_at: Option<OffsetDateTime>,
    /// `ok`, `failed`, or `None` when never verified.
    pub status: Option<String>,
    pub failed_seq: Option<u64>,
    pub failure_reason: Option<String>,
}

#[cfg(test)]
mod tests {
    use std::future::pending;

    use futures::FutureExt;
    use futures::future::BoxFuture;

    use super::*;

    fn shard(id: &str) -> ShardId {
        ShardId::parse(id).unwrap()
    }

    fn answers(rows: Vec<u32>) -> BoxFuture<'static, Result<Vec<u32>, AppError>> {
        async move { Ok(rows) }.boxed()
    }

    #[tokio::test(start_paused = true)]
    async fn a_shard_that_does_not_answer_is_named_and_the_others_are_kept() {
        let queries = vec![
            (shard("s1"), pending().boxed()),
            (shard("s0"), answers(vec![1, 2])),
            (shard("s2"), answers(vec![3])),
        ];
        let report = PartialReport::collect(fan_out(queries, SHARD_TIMEOUT)).await;
        assert_eq!(
            report.answered,
            vec![(shard("s0"), vec![1, 2]), (shard("s2"), vec![3])]
        );
        assert_eq!(report.shards_failed(), [&shard("s1")]);
        assert_eq!(report.failed[0].reason, "no answer within 10 s");
    }

    #[tokio::test]
    async fn a_failing_shard_is_reported_with_its_error() {
        let failing = async { Err(AppError::unavailable("the database is unavailable")) }.boxed();
        let queries = vec![(shard("s0"), answers(vec![7])), (shard("s1"), failing)];
        let report = PartialReport::collect(fan_out(queries, SHARD_TIMEOUT)).await;
        assert_eq!(report.answered, vec![(shard("s0"), vec![7])]);
        assert_eq!(
            report.failed,
            vec![ShardFailure {
                shard: shard("s1"),
                reason: "unavailable: the database is unavailable".into(),
            }]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn answers_arrive_as_each_shard_answers() {
        let slow = async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok(vec![2])
        }
        .boxed();
        let queries = vec![(shard("s0"), slow), (shard("s1"), answers(vec![1]))];
        let mut outcomes = std::pin::pin!(fan_out(queries, SHARD_TIMEOUT));
        let first = outcomes.next().await.unwrap();
        assert_eq!(
            first,
            ShardOutcome::Answered {
                shard: shard("s1"),
                rows: vec![1]
            }
        );
        let second = outcomes.next().await.unwrap();
        assert!(matches!(second, ShardOutcome::Answered { shard: s, .. } if s == shard("s0")));
        assert!(outcomes.next().await.is_none());
    }
}
