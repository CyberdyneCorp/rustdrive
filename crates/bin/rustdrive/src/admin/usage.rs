//! `rustdrive admin usage reconcile|snapshots` (change `quotas-usage-metering`, Q12, Q17;
//! task 3.6): reconcile one tenant's counters now (or only print the drift with `--dry-run`),
//! and export daily usage snapshots, with physical bytes, as a table or CSV.
//!
//! `reconcile` acts through the database of the shard that holds the tenant; `snapshots` reads every configured shard, like `admin report`, and fails when one does not
//! answer rather than export a partial range.

use std::fmt::Write as _;
use std::sync::Arc;

use anyhow::{Context as _, bail};
use clap::{Args, Subcommand};
use rustdrive_application::ErrorCode;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::quota::operator as quota;
use rustdrive_application::quota::{Drift, UsageReconcile};
use rustdrive_application::tenancy::reports::UsageSnapshotRow;
use rustdrive_domain::{OrgId, PlanName};
use rustdrive_postgres::PgUsageReconcileReader;
use time::Date;
use time::macros::format_description;

use super::catalog::{open_shards, tenant_database};
use super::quota::{at, bytes};
use crate::config::Config;
use crate::wiring;

#[derive(Debug, Subcommand)]
pub enum UsageCommand {
    /// Recompute a tenant's counters from its versions and uploads now and correct them.
    Reconcile(ReconcileArgs),
    /// Daily usage snapshots of a tenant or of every tenant.
    Snapshots(SnapshotsArgs),
}

#[derive(Debug, Args)]
pub struct ReconcileArgs {
    /// Organization ID of the tenant.
    #[arg(long)]
    pub tenant: String,
    /// Print the drift and change nothing.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
#[command(group = clap::ArgGroup::new("who").required(true).args(["tenant", "all"]))]
pub struct SnapshotsArgs {
    /// Organization ID of the tenant.
    #[arg(long)]
    pub tenant: Option<String>,
    /// Every tenant of every shard.
    #[arg(long)]
    pub all: bool,
    /// First day (YYYY-MM-DD, UTC).
    #[arg(long, value_parser = parse_day)]
    pub from: Date,
    /// Last day, included.
    #[arg(long, value_parser = parse_day)]
    pub to: Date,
    /// Comma-separated values with a header line instead of a table.
    #[arg(long)]
    pub csv: bool,
}

fn parse_day(value: &str) -> Result<Date, String> {
    Date::parse(value, format_description!("[year]-[month]-[day]"))
        .map_err(|e| format!("not a YYYY-MM-DD day: {e}"))
}

pub async fn run(config: &Config, command: UsageCommand) -> anyhow::Result<()> {
    match command {
        UsageCommand::Reconcile(args) => reconcile(config, &args).await,
        UsageCommand::Snapshots(args) => snapshots(config, &args).await,
    }
}

async fn reconcile(config: &Config, args: &ReconcileArgs) -> anyhow::Result<()> {
    let db = tenant_database(config, &args.tenant).await?;
    let uow = wiring::postgres::unit_of_work(&db);
    let org = OrgId::new(&args.tenant);
    let tenant = match quota::tenant(&*uow, &org).await {
        Err(err) if err.is(ErrorCode::NotFound) => {
            bail!("no tenant for organization `{}`", args.tenant)
        }
        other => other?,
    };
    let reconcile = UsageReconcile::new(
        uow,
        Arc::new(PgUsageReconcileReader::new(&db)),
        Arc::new(SystemClock),
        config.quotas.settings().levels,
        wiring::quotas::reconcile_settings(&config.usage),
    );
    let drift = reconcile
        .reconcile_tenant(tenant, args.dry_run)
        .await
        .context("reconcile")?;
    let Some(drift) = drift else {
        bail!(
            "tenant `{}` is not active on this shard (fenced, moving or moved)",
            args.tenant
        );
    };
    print_stdout(&render_drift(&args.tenant, &drift, args.dry_run));
    Ok(())
}

/// `+n`, `-n` or `0`.
fn signed(value: i64) -> String {
    if value > 0 {
        format!("+{value}")
    } else {
        value.to_string()
    }
}

/// The drift per scope, and what was done about it.
fn render_drift(org: &str, drift: &Drift, dry_run: bool) -> String {
    let mut out = format!(
        "tenant {org}: logical {} bytes, reserved {} bytes\n",
        signed(drift.tenant.logical),
        signed(drift.tenant.reserved)
    );
    for (subject, delta) in &drift.users {
        let _ = writeln!(
            out,
            "user {}: logical {} bytes, reserved {} bytes",
            subject.as_str(),
            signed(delta.logical),
            signed(delta.reserved)
        );
    }
    out.push_str(match (drift.is_zero(), dry_run) {
        (true, _) => "no drift\n",
        (false, true) => "dry run: nothing changed\n",
        (false, false) => "corrected\n",
    });
    out
}

async fn snapshots(config: &Config, args: &SnapshotsArgs) -> anyhow::Result<()> {
    if args.from > args.to {
        bail!("--from is after --to");
    }
    let org = args.tenant.as_deref().map(OrgId::new);
    let mut rows = Vec::new();
    let mut held = false;
    for shard in open_shards(config)? {
        let failed = || format!("shard {} did not answer", shard.id);
        if let Some(org) = &org {
            let holdings = shard.admin.holdings().await.with_context(failed)?;
            held |= holdings.iter().any(|h| h.org.as_ref() == Some(org));
        }
        let found = shard
            .admin
            .usage_snapshots(org.as_ref(), args.from, args.to);
        rows.extend(found.await.with_context(failed)?);
    }
    if let (Some(org), false) = (&org, held) {
        bail!("no tenant for organization `{}`", org.as_str());
    }
    rows.sort_by(|a, b| (a.org.as_str(), a.day).cmp(&(b.org.as_str(), b.day)));
    let text = if args.csv {
        render_csv(&rows)
    } else {
        render_table(&rows)
    };
    print_stdout(&text);
    Ok(())
}

/// The CSV header; one line per snapshot follows.
const CSV_HEADER: &str = "organization,day,logical_bytes,peak_bytes,reserved_bytes,\
                          physical_bytes,versions,plan,limit_bytes,taken_at";

/// One CSV field: quoted when it holds a comma, a quote or a line break.
fn field(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

fn render_csv(rows: &[UsageSnapshotRow]) -> String {
    let mut out = format!("{CSV_HEADER}\n");
    for s in rows {
        let fields = [
            field(s.org.as_str()),
            s.day.to_string(),
            s.logical_bytes.to_string(),
            s.peak_bytes.to_string(),
            s.reserved_bytes.to_string(),
            s.physical_bytes.to_string(),
            s.versions.to_string(),
            s.plan.as_ref().map_or("", PlanName::as_str).to_owned(),
            s.limit_bytes.map(|l| l.to_string()).unwrap_or_default(),
            at(Some(s.taken_at)),
        ];
        out.push_str(&fields.join(","));
        out.push('\n');
    }
    out
}

fn render_table(rows: &[UsageSnapshotRow]) -> String {
    if rows.is_empty() {
        return "no snapshots\n".to_owned();
    }
    rows.iter().fold(String::new(), |mut out, s| {
        let _ = writeln!(
            out,
            "{} {}  used {}  peak {}  pending {}  physical {}  versions {}  plan {}  \
             limit {}  taken {}",
            s.org.as_str(),
            s.day,
            s.logical_bytes,
            s.peak_bytes,
            s.reserved_bytes,
            s.physical_bytes,
            s.versions,
            s.plan.as_ref().map_or("none", PlanName::as_str),
            bytes(s.limit_bytes),
            at(Some(s.taken_at)),
        );
        out
    })
}

#[allow(clippy::print_stdout, reason = "the command prints its report")]
fn print_stdout(text: &str) {
    print!("{text}");
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use rustdrive_application::ports::UsageDelta;
    use rustdrive_domain::{SubjectId, TenantId};
    use time::macros::{date, datetime};

    use super::*;

    #[derive(Debug, Parser)]
    struct Cli {
        #[command(subcommand)]
        command: UsageCommand,
    }

    fn parse(args: &[&str]) -> Result<UsageCommand, clap::Error> {
        Cli::try_parse_from(std::iter::once("usage").chain(args.iter().copied())).map(|c| c.command)
    }

    #[test]
    fn reconcile_takes_a_tenant_and_a_dry_run_flag() {
        let UsageCommand::Reconcile(args) =
            parse(&["reconcile", "--tenant", "o", "--dry-run"]).unwrap()
        else {
            panic!("not reconcile")
        };
        assert!(args.dry_run);
        assert!(parse(&["reconcile"]).is_err());
    }

    #[test]
    fn snapshots_take_one_tenant_or_all_and_a_day_range() {
        let UsageCommand::Snapshots(args) = parse(&[
            "snapshots",
            "--all",
            "--from",
            "2026-11-01",
            "--to",
            "2026-11-30",
            "--csv",
        ])
        .unwrap() else {
            panic!("not snapshots")
        };
        assert!(args.all && args.csv);
        assert_eq!(
            (args.from, args.to),
            (date!(2026 - 11 - 01), date!(2026 - 11 - 30))
        );
        let range = ["--from", "2026-11-01", "--to", "2026-11-30"];
        let with = |who: &[&str]| {
            let mut a = vec!["snapshots"];
            a.extend_from_slice(who);
            a.extend_from_slice(&range);
            parse(&a)
        };
        assert!(with(&["--tenant", "o"]).is_ok());
        assert!(with(&[]).is_err(), "a tenant or --all");
        assert!(with(&["--tenant", "o", "--all"]).is_err());
        assert!(
            parse(&[
                "snapshots",
                "--all",
                "--from",
                "11/01/2026",
                "--to",
                "2026-11-30"
            ])
            .is_err()
        );
    }

    fn snapshot(org: &str, day: Date, plan: Option<&str>) -> UsageSnapshotRow {
        UsageSnapshotRow {
            tenant: TenantId::from_uuid(uuid::Uuid::from_u128(1)),
            org: OrgId::new(org),
            day,
            logical_bytes: 70,
            peak_bytes: 80,
            reserved_bytes: 5,
            physical_bytes: 60,
            versions: 3,
            plan: plan.map(|p| PlanName::parse(p).unwrap()),
            limit_bytes: plan.map(|_| 100),
            taken_at: datetime!(2026-12-15 03:00 UTC),
        }
    }

    #[test]
    fn the_csv_has_a_header_and_one_line_per_snapshot() {
        let rows = [
            snapshot("org-a", date!(2026 - 12 - 14), Some("pro")),
            snapshot("org,b", date!(2026 - 12 - 14), None),
        ];
        assert_eq!(
            render_csv(&rows),
            "organization,day,logical_bytes,peak_bytes,reserved_bytes,physical_bytes,versions,\
             plan,limit_bytes,taken_at\n\
             org-a,2026-12-14,70,80,5,60,3,pro,100,2026-12-15T03:00:00Z\n\
             \"org,b\",2026-12-14,70,80,5,60,3,,,2026-12-15T03:00:00Z\n"
        );
        assert_eq!(render_csv(&[]), format!("{CSV_HEADER}\n"));
    }

    #[test]
    fn the_table_lists_each_snapshot() {
        let rows = [snapshot("org-a", date!(2026 - 12 - 14), Some("pro"))];
        assert_eq!(
            render_table(&rows),
            "org-a 2026-12-14  used 70  peak 80  pending 5  physical 60  versions 3  plan pro  \
             limit 100 bytes  taken 2026-12-15T03:00:00Z\n"
        );
        assert_eq!(render_table(&[]), "no snapshots\n");
    }

    #[test]
    fn the_drift_is_printed_per_scope() {
        let drift = Drift {
            tenant: UsageDelta {
                logical: 40,
                reserved: -3,
            },
            users: vec![(
                SubjectId::new("alice"),
                UsageDelta {
                    logical: 40,
                    reserved: -3,
                },
            )],
        };
        assert_eq!(
            render_drift("org-a", &drift, true),
            "tenant org-a: logical +40 bytes, reserved -3 bytes\n\
             user alice: logical +40 bytes, reserved -3 bytes\n\
             dry run: nothing changed\n"
        );
        assert!(render_drift("org-a", &drift, false).ends_with("corrected\n"));
        let none = Drift::default();
        assert_eq!(
            render_drift("org-a", &none, false),
            "tenant org-a: logical 0 bytes, reserved 0 bytes\nno drift\n"
        );
    }
}
