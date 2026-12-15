//! `rustdrive admin quota plan|override|status|sync` (change `quotas-usage-metering`, Q4, Q5,
//! Q7; task 3.6): operators record a tenant's plan (`operator` plan source), set or clear its
//! limit override, read its plan cache and counters, and queue a plan sync. Plans and
//! overrides are audited (`quota.plan_changed`, `quota.override_set`) with actor
//! `operator:cli`; no REST route changes either.
//!
//! The commands act through the database of the shard that holds the tenant, and change
//! nothing while a move fences it; they need no running server (`quota sync` queues a job a
//! worker runs).

use std::fmt::Write as _;

use anyhow::{Context as _, bail};
use clap::{Args, Subcommand};
use rustdrive_application::ErrorCode;
use rustdrive_application::ports::id_gen::{IdGen, UuidV7Ids};
use rustdrive_application::ports::{Clock, TenantQuota, clock::SystemClock};
use rustdrive_application::quota::operator::{self as quota, OverrideChange, RecordedPlan};
use rustdrive_application::usecases::keys::operator;
use rustdrive_domain::{JobId, OrgId, PlanName, Timestamp};
use time::format_description::well_known::Rfc3339;

use super::catalog::tenant_database;
use crate::config::{Config, PlanSource};
use crate::wiring;

#[derive(Debug, Subcommand)]
pub enum QuotaCommand {
    /// Record the plan a tenant bought (plan source `operator`; audited).
    Plan(PlanArgs),
    /// Set or clear a tenant's limit override (audited).
    Override(OverrideArgs),
    /// Show a tenant's plan, limit, sync state and usage.
    Status(TenantArgs),
    /// Queue a plan sync of a tenant now.
    Sync(TenantArgs),
}

impl QuotaCommand {
    /// The organization ID of the tenant the command acts on.
    fn tenant(&self) -> &str {
        match self {
            Self::Plan(args) => &args.tenant,
            Self::Override(args) => &args.tenant,
            Self::Status(args) | Self::Sync(args) => &args.tenant,
        }
    }
}

#[derive(Debug, Args)]
pub struct TenantArgs {
    /// Organization ID of the tenant.
    #[arg(long)]
    pub tenant: String,
}

#[derive(Debug, Args)]
pub struct PlanArgs {
    /// Organization ID of the tenant.
    #[arg(long)]
    pub tenant: String,
    /// A plan of `quotas.plans`.
    #[arg(long, value_parser = parse_plan)]
    pub plan: PlanName,
    /// When the plan ends (RFC 3339); the next sync after it puts the tenant on the fallback
    /// plan.
    #[arg(long, value_parser = parse_time)]
    pub expires: Option<Timestamp>,
}

#[derive(Debug, Args)]
#[command(group = clap::ArgGroup::new("value").required(true).args(["bytes", "clear"]))]
pub struct OverrideArgs {
    /// Organization ID of the tenant.
    #[arg(long)]
    pub tenant: String,
    /// The limit in bytes, replacing the plan's while set.
    #[arg(long)]
    pub bytes: Option<u64>,
    /// Remove the override: the plan's limit applies again.
    #[arg(long)]
    pub clear: bool,
    /// Why (kept in the audit log).
    #[arg(long)]
    pub reason: String,
}

fn parse_plan(value: &str) -> Result<PlanName, String> {
    PlanName::parse(value).map_err(|e| e.to_string())
}

fn parse_time(value: &str) -> Result<Timestamp, String> {
    Timestamp::parse(value, &Rfc3339).map_err(|e| format!("not an RFC 3339 time: {e}"))
}

pub async fn run(config: &Config, command: QuotaCommand) -> anyhow::Result<()> {
    if matches!(command, QuotaCommand::Plan(_)) && config.quotas.plan_source != PlanSource::Operator
    {
        bail!(
            "quotas.plan_source is \"pyloros\": plans come from Pyloros entitlements, \
             not from this command"
        );
    }
    let org = OrgId::new(command.tenant());
    let uow = wiring::postgres::unit_of_work(&tenant_database(config, org.as_str()).await?);
    let quotas = config.quotas.settings();
    let now = SystemClock.now();
    let result = match command {
        QuotaCommand::Plan(args) => {
            let recorded = RecordedPlan {
                plan: args.plan,
                expires_at: args.expires,
            };
            let target = (&org, Some(&recorded));
            let done = quota::record_plan(&*uow, &quotas, target, &operator(), now).await;
            done.map(|q| render_quota(&org, &q))
        }
        QuotaCommand::Override(args) => {
            let change = OverrideChange {
                bytes: args.bytes.filter(|_| !args.clear),
                reason: &args.reason,
            };
            let done = quota::set_override(&*uow, &quotas, (&org, change), &operator(), now).await;
            done.map(|q| render_quota(&org, &q))
        }
        QuotaCommand::Status(_) => {
            let done = quota::status(&*uow, &org).await;
            done.map(|s| render_status(&org, &s))
        }
        QuotaCommand::Sync(_) => {
            let job = JobId::from_uuid(UuidV7Ids.next());
            let done = quota::request_sync(&*uow, &org, job, now).await;
            done.map(|id| format!("queued plan sync {id} for tenant {}\n", org.as_str()))
        }
    };
    match result {
        Ok(text) => {
            print_stdout(&text);
            Ok(())
        }
        Err(err) if err.is(ErrorCode::NotFound) => {
            bail!("no tenant for organization `{}`", org.as_str())
        }
        Err(err) => Err(err).context("quota command"),
    }
}

/// A byte count, or `unlimited`.
pub(super) fn bytes(value: Option<u64>) -> String {
    value.map_or_else(|| "unlimited".to_owned(), |b| format!("{b} bytes"))
}

pub(super) fn at(value: Option<Timestamp>) -> String {
    value.map_or_else(
        || "never".to_owned(),
        |t| t.format(&Rfc3339).unwrap_or_else(|_| t.to_string()),
    )
}

/// The one-line result of `plan` and `override`.
fn render_quota(org: &OrgId, q: &TenantQuota) -> String {
    let plan = q.plan.as_ref().map_or("none", PlanName::as_str);
    let mut line = format!(
        "tenant {}: plan {plan} ({}), limit {}",
        org.as_str(),
        q.plan_status.as_str(),
        bytes(q.effective_limit()),
    );
    if let Some(reason) = q.override_bytes.and(q.override_reason.as_deref()) {
        let _ = write!(line, " (override: {reason})");
    }
    line.push('\n');
    line
}

/// `quota status`: one `key: value` line per field.
fn render_status(org: &OrgId, s: &quota::QuotaStatus) -> String {
    let mut rows = vec![("tenant", org.as_str().to_owned())];
    if let Some(q) = &s.quota {
        let operator_plan = q.operator_plan.as_ref().map_or_else(
            || "none".to_owned(),
            |p| format!("{}, expires {}", p.as_str(), at(q.operator_plan_expires_at)),
        );
        rows.extend([
            (
                "plan",
                q.plan.as_ref().map_or("none", PlanName::as_str).to_owned(),
            ),
            ("plan status", q.plan_status.as_str().to_owned()),
            ("plan limit", bytes(q.plan_limit_bytes)),
            ("override", override_text(q)),
            ("limit", bytes(q.effective_limit())),
            (
                "entitlement",
                q.entitlement_id.clone().unwrap_or("none".into()),
            ),
            ("entitlement expires", at(q.entitlement_expires_at)),
            ("operator plan", operator_plan),
            ("synced", at(q.synced_at)),
            ("sync error", sync_error(q)),
        ]);
    }
    if let Some(u) = &s.usage {
        rows.extend([
            ("used", format!("{} bytes", u.counters.logical)),
            ("pending", format!("{} bytes", u.counters.reserved)),
            ("level", format!("{}%", u.counters.level.percent())),
            ("peak today", format!("{} bytes", u.peak)),
            ("reconciled", at(u.reconciled_at)),
        ]);
    }
    let width = rows.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
    rows.iter().fold(String::new(), |mut out, (k, v)| {
        let _ = writeln!(out, "{k:width$}  {v}");
        out
    })
}

fn override_text(q: &TenantQuota) -> String {
    match (q.override_bytes, q.override_reason.as_deref()) {
        (Some(b), Some(reason)) => format!("{b} bytes ({reason})"),
        (Some(b), None) => format!("{b} bytes"),
        _ => "none".to_owned(),
    }
}

fn sync_error(q: &TenantQuota) -> String {
    match &q.sync_error {
        Some(error) => format!("{error} ({} failures in a row)", q.sync_failures),
        None => "none".to_owned(),
    }
}

#[allow(clippy::print_stdout, reason = "the command prints its report")]
fn print_stdout(text: &str) {
    print!("{text}");
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use rustdrive_domain::{PlanStatus, TenantId};
    use time::macros::datetime;

    use super::*;

    #[derive(Debug, Parser)]
    struct Cli {
        #[command(subcommand)]
        command: QuotaCommand,
    }

    fn parse(args: &[&str]) -> Result<QuotaCommand, clap::Error> {
        Cli::try_parse_from(std::iter::once("quota").chain(args.iter().copied())).map(|c| c.command)
    }

    #[test]
    fn plan_takes_a_valid_plan_and_an_optional_rfc3339_expiry() {
        let QuotaCommand::Plan(args) = parse(&[
            "plan",
            "--tenant",
            "org-a",
            "--plan",
            "pro",
            "--expires",
            "2027-01-01T00:00:00Z",
        ])
        .unwrap() else {
            panic!("not plan")
        };
        assert_eq!(args.plan.as_str(), "pro");
        assert_eq!(args.expires, Some(datetime!(2027-01-01 00:00 UTC)));
        assert!(parse(&["plan", "--tenant", "o", "--plan", "Pro!"]).is_err());
        assert!(
            parse(&[
                "plan",
                "--tenant",
                "o",
                "--plan",
                "pro",
                "--expires",
                "soon"
            ])
            .is_err()
        );
        assert!(parse(&["plan", "--plan", "pro"]).is_err());
    }

    #[test]
    fn override_needs_bytes_or_clear_and_a_reason() {
        let QuotaCommand::Override(args) =
            parse(&["override", "--tenant", "o", "--bytes", "5", "--reason", "r"]).unwrap()
        else {
            panic!("not override")
        };
        assert_eq!(
            (args.bytes, args.clear, args.reason.as_str()),
            (Some(5), false, "r")
        );
        assert!(parse(&["override", "--tenant", "o", "--clear", "--reason", "r"]).is_ok());
        assert!(parse(&["override", "--tenant", "o", "--reason", "r"]).is_err());
        assert!(parse(&["override", "--tenant", "o", "--bytes", "5"]).is_err());
        let both = [
            "override", "--tenant", "o", "--bytes", "5", "--clear", "--reason", "r",
        ];
        assert!(parse(&both).is_err());
    }

    #[test]
    fn status_and_sync_take_a_tenant() {
        assert!(matches!(
            parse(&["status", "--tenant", "o"]),
            Ok(QuotaCommand::Status(_))
        ));
        assert!(matches!(
            parse(&["sync", "--tenant", "o"]),
            Ok(QuotaCommand::Sync(_))
        ));
        assert!(parse(&["sync"]).is_err());
    }

    fn quota_row() -> TenantQuota {
        TenantQuota {
            tenant: TenantId::from_uuid(uuid::Uuid::from_u128(1)),
            plan: Some(PlanName::parse("pro").unwrap()),
            plan_status: PlanStatus::Operator,
            plan_limit_bytes: Some(1_000),
            synced_at: Some(datetime!(2026-12-14 12:00 UTC)),
            override_bytes: Some(5_000),
            override_reason: Some("migration".into()),
            entitlement_id: Some("operator".into()),
            entitlement_expires_at: None,
            sync_error: None,
            sync_failures: 0,
            operator_plan: Some(PlanName::parse("pro").unwrap()),
            operator_plan_expires_at: None,
        }
    }

    #[test]
    fn the_quota_line_names_the_plan_its_source_and_the_effective_limit() {
        let org = OrgId::new("org-a");
        assert_eq!(
            render_quota(&org, &quota_row()),
            "tenant org-a: plan pro (operator), limit 5000 bytes (override: migration)\n"
        );
        let plain = TenantQuota {
            override_bytes: None,
            override_reason: None,
            plan_limit_bytes: None,
            ..quota_row()
        };
        assert_eq!(
            render_quota(&org, &plain),
            "tenant org-a: plan pro (operator), limit unlimited\n"
        );
    }

    #[test]
    fn the_status_lists_the_plan_cache_aligned() {
        let status = quota::QuotaStatus {
            tenant: TenantId::from_uuid(uuid::Uuid::from_u128(1)),
            quota: Some(quota_row()),
            usage: None,
        };
        let text = render_status(&OrgId::new("org-a"), &status);
        assert!(text.starts_with("tenant               org-a\n"), "{text}");
        assert!(
            text.contains("override             5000 bytes (migration)\n"),
            "{text}"
        );
        assert!(
            text.contains("synced               2026-12-14T12:00:00Z\n"),
            "{text}"
        );
        assert!(
            text.contains("operator plan        pro, expires never\n"),
            "{text}"
        );
    }
}
