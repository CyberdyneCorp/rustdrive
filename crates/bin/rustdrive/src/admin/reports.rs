//! `rustdrive admin report usage|jobs|audit` (phase 8, decision T20): reports across shards
//! with a per-shard timeout and partial results.
//!
//! Every configured shard is asked at once, each for at most 10 s. The output is one JSON
//! object per line: each shard's rows (or its error) as soon as it answers, then a summary
//! naming the shards that answered and those that failed. A report with a failed shard exits
//! non-zero after printing everything the other shards answered. Reports read the shards
//! only, so they work while the catalog is down. A database whose identity names another shard
//! than the configuration (a crossed configuration) fails as that shard's outcome; one without
//! an identity yet (before `catalog init`) is reported.

use std::future::Future;

use anyhow::bail;
use clap::Subcommand;
use rustdrive_application::AppError;
use rustdrive_application::tenancy::reports::{
    AuditState, JobBacklog, PartialReport, SHARD_TIMEOUT, ShardOutcome, TenantUsage, fan_out,
};
use rustdrive_domain::shard::ShardId;
use rustdrive_postgres::shard_admin::ShardAdmin;
use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;

use super::catalog::{OpenShard, open_shards, say};
use crate::config::Config;

#[derive(Debug, Subcommand)]
pub enum ReportCommand {
    /// Storage use per tenant.
    Usage,
    /// Job backlog per shard and kind.
    Jobs,
    /// Audit verification state per tenant.
    Audit,
}

pub async fn run(config: &Config, command: ReportCommand) -> anyhow::Result<()> {
    let shards = open_shards(config)?;
    match command {
        ReportCommand::Usage => {
            report("usage", &shards, |s| async move { s.usage().await }, usage).await
        }
        ReportCommand::Jobs => {
            report(
                "jobs",
                &shards,
                |s| async move { s.job_backlog().await },
                jobs,
            )
            .await
        }
        ReportCommand::Audit => {
            report(
                "audit",
                &shards,
                |s| async move { s.audit_states().await },
                audit,
            )
            .await
        }
    }
}

/// Asks every shard `query` (once its identity matches), prints each answer as it arrives
/// (rows as `row` renders them), then the summary.
async fn report<T, F>(
    name: &str,
    shards: &[OpenShard],
    query: impl Fn(ShardAdmin) -> F,
    row: fn(&T) -> Value,
) -> anyhow::Result<()>
where
    F: Future<Output = Result<Vec<T>, AppError>>,
{
    let queries = shards.iter().map(|shard| {
        let (id, admin) = (shard.id.clone(), shard.admin.clone());
        let rows = query(shard.admin.clone());
        let checked = async move {
            ensure_identity(&id, &admin).await?;
            rows.await
        };
        (shard.id.clone(), checked)
    });
    let print = |outcome: &ShardOutcome<T>| say(&outcome_line(name, outcome, row).to_string());
    let report = PartialReport::collect_each(fan_out(queries, SHARD_TIMEOUT), print).await;
    say(&summary(name, &report).to_string());
    let failed = report.shards_failed();
    if failed.is_empty() {
        return Ok(());
    }
    let failed: Vec<&str> = failed.iter().map(|s| s.as_str()).collect();
    bail!(
        "partial {name} report: shards {} did not answer",
        failed.join(", ")
    )
}

/// Refuses a database whose identity names another shard than `id`.
async fn ensure_identity(id: &ShardId, admin: &ShardAdmin) -> Result<(), AppError> {
    match admin.identity().await? {
        Some(found) if found.shard != id.as_str() => Err(AppError::conflict(format!(
            "the database configured as shard {id} is shard {}",
            found.shard
        ))),
        _ => Ok(()),
    }
}

fn outcome_line<T>(name: &str, outcome: &ShardOutcome<T>, row: fn(&T) -> Value) -> Value {
    match outcome {
        ShardOutcome::Answered { shard, rows } => json!({
            "report": name,
            "shard": shard.as_str(),
            "rows": rows.iter().map(row).collect::<Vec<_>>(),
        }),
        ShardOutcome::Failed(failure) => json!({
            "report": name,
            "shard": failure.shard.as_str(),
            "error": failure.reason,
        }),
    }
}

fn summary<T>(name: &str, report: &PartialReport<T>) -> Value {
    let answered: Vec<&str> = report.answered.iter().map(|(s, _)| s.as_str()).collect();
    let failed: Vec<&str> = report
        .shards_failed()
        .into_iter()
        .map(ShardId::as_str)
        .collect();
    json!({
        "report": name,
        "shards_answered": answered,
        "shards_failed": failed,
    })
}

fn usage(u: &TenantUsage) -> Value {
    json!({
        "tenant": u.tenant.to_string(),
        "org": u.org.as_str(),
        "residency": u.residency.as_str(),
        "blobs": u.blobs,
        "bytes": u.bytes,
        "quota_bytes": u.quota_bytes,
    })
}

fn jobs(j: &JobBacklog) -> Value {
    json!({
        "kind": j.kind,
        "queued": j.queued,
        "running": j.running,
        "dead": j.dead,
        "oldest_due_seconds": j.oldest_due_seconds,
    })
}

fn audit(a: &AuditState) -> Value {
    json!({
        "tenant": a.tenant.to_string(),
        "org": a.org.as_str(),
        "head_seq": a.head_seq,
        "verified_seq": a.verified_seq,
        "verified_at": a.verified_at.and_then(|t| t.format(&Rfc3339).ok()),
        "status": a.status,
        "failed_seq": a.failed_seq,
        "failure_reason": a.failure_reason,
    })
}

#[cfg(test)]
mod tests {
    use rustdrive_application::tenancy::reports::ShardFailure;
    use rustdrive_domain::shard::Residency;
    use rustdrive_domain::{OrgId, TenantId};
    use uuid::Uuid;

    use super::*;

    fn shard(id: &str) -> ShardId {
        ShardId::parse(id).unwrap()
    }

    #[test]
    fn each_shard_prints_its_rows_or_its_error() {
        let row = TenantUsage {
            tenant: TenantId::from_uuid(Uuid::nil()),
            org: OrgId::new("acme"),
            residency: Residency::Active,
            blobs: 2,
            bytes: 10,
            quota_bytes: None,
            quota: rustdrive_application::tenancy::reports::QuotaFigures::default(),
        };
        let answered = ShardOutcome::Answered {
            shard: shard("s0"),
            rows: vec![row],
        };
        let line = outcome_line("usage", &answered, usage);
        assert_eq!(line["shard"], "s0");
        assert_eq!(line["rows"][0]["org"], "acme");
        assert_eq!(line["rows"][0]["bytes"], 10);
        let failed = ShardOutcome::<TenantUsage>::Failed(ShardFailure {
            shard: shard("s1"),
            reason: "no answer within 10 s".into(),
        });
        let line = outcome_line("usage", &failed, usage);
        assert_eq!(line["error"], "no answer within 10 s");
    }

    #[test]
    fn the_summary_names_the_failed_shards() {
        let report = PartialReport::<TenantUsage> {
            answered: vec![(shard("s0"), vec![])],
            failed: vec![ShardFailure {
                shard: shard("s1"),
                reason: "down".into(),
            }],
        };
        let line = summary("usage", &report);
        assert_eq!(line["shards_answered"], json!(["s0"]));
        assert_eq!(line["shards_failed"], json!(["s1"]));
    }
}
