//! `rustdrive admin audit verify [--from <seq>] [--anchors | --no-anchors]` (task 11.3, W2-AUDIT;
//! the anchor step is phase 6's W2-ANCHOR, decision C14).
//!
//! Exit status: 0 when everything checked passed; 1 when the chain, a checkpoint or an anchor
//! fails (naming the sequence); 3 when the chain passed but the anchors could not be checked
//! (the Arweave gateway is unreachable, `arweave.mode` is `off`, or no wallet address is set).
//! A chain that failed skips the anchor step: the outcome is 1 either way.
//!
//! With several shards (phase 8) the command reads the shard the catalog places the tenant on.

use std::fmt::Write as _;
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{anyhow, bail};
use clap::{Args, Subcommand};
use rustdrive_application::audit::anchors::{AnchorReport, AnchorStatus};
use rustdrive_application::audit::{VerifyReport, verify_chain};
use rustdrive_application::ports::Clock;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::tenant_directory::TenantDirectory as _;
use rustdrive_application::usecases::anchoring::verify::anchor_step;
use rustdrive_domain::{OrgId, TenantId};
use rustdrive_postgres::catalog::PgTenantDirectory;
use rustdrive_postgres::{Database, DbSettings};
use secrecy::ExposeSecret as _;

use crate::config::Config;
use crate::wiring;

#[derive(Debug, Subcommand)]
pub enum AuditCommand {
    /// Re-compute a tenant's hash chain, check its signed checkpoints and their anchors on
    /// Arweave. Exits 1 at the first entry, checkpoint or anchor that fails, naming its
    /// sequence number, and 3 when the anchors could not be checked.
    Verify(VerifyArgs),
}

#[derive(Debug, Args)]
pub struct VerifyArgs {
    /// Organization ID of the tenant.
    #[arg(long)]
    pub tenant: String,
    /// Start at this sequence number instead of the beginning.
    #[arg(long)]
    pub from: Option<i64>,
    /// Check the checkpoint anchors on Arweave (the default when the tenant has anchoring
    /// enabled).
    #[arg(long, conflicts_with = "no_anchors")]
    pub anchors: bool,
    /// Skip the anchor check.
    #[arg(long)]
    pub no_anchors: bool,
}

impl VerifyArgs {
    /// `None`: as the tenant's anchoring setting says.
    fn anchors(&self) -> Option<bool> {
        match (self.anchors, self.no_anchors) {
            (true, _) => Some(true),
            (_, true) => Some(false),
            _ => None,
        }
    }
}

/// Why the anchor step can be `unchecked`.
const UNCHECKED_CAUSES: &str =
    "Arweave gateway unreachable, arweave.mode off, or no wallet address";

/// The chain passed, but its anchors could not be checked: neither a pass nor a failure.
#[derive(Debug, thiserror::Error)]
#[error("the checkpoint anchors could not be checked ({UNCHECKED_CAUSES})")]
pub struct AnchorsUnchecked;

/// The exit status `err` calls for when it is not the general failure (1).
pub fn exit_status(err: &anyhow::Error) -> Option<ExitCode> {
    err.downcast_ref::<AnchorsUnchecked>()
        .map(|_| ExitCode::from(3))
}

pub async fn run(config: &Config, command: AuditCommand) -> anyhow::Result<()> {
    match command {
        AuditCommand::Verify(args) => verify(config, &args).await,
    }
}

/// Reads through the tenant's shard (`database.url` with one database): verification needs no
/// write access.
async fn verify(config: &Config, args: &VerifyArgs) -> anyhow::Result<()> {
    let url = tenant_database_url(config, &args.tenant).await?;
    let log = wiring::audit::connect(Some(&url), 2)?;
    let kms = wiring::kms::kms(config);
    let tenant = log
        .resolve_tenant(&args.tenant)
        .await?
        .ok_or_else(|| anyhow!("no tenant for organization `{}`", args.tenant))?;
    let policy = config.audit_verify_policy();
    let from = args.from.unwrap_or(1);
    let mut report = verify_chain(&log, &*kms, &policy, tenant, from, SystemClock.now()).await?;
    if report.first_failed_seq.is_none() {
        report.anchors = anchors(config, &url, &log, tenant, args.anchors()).await?;
    }
    print_stdout(&render(&args.tenant, &report));
    outcome(&report)
}

/// The database holding `org`'s tenant: the only one, or with several shards the one the
/// catalog places it on.
async fn tenant_database_url(config: &Config, org: &str) -> anyhow::Result<String> {
    let mut shards = config.database.shard_connections()?;
    if shards.len() <= 1 {
        let url = config.database_url();
        return url
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("database.url is not set"));
    }
    let catalog = wiring::postgres::catalog(config)?;
    let placement = PgTenantDirectory::new(&catalog, Arc::new(UuidV7Ids))
        .by_org(&OrgId::new(org))
        .await?
        .ok_or_else(|| anyhow!("no tenant for organization `{org}`"))?;
    let shard = shards.remove(&placement.shard).ok_or_else(|| {
        anyhow!(
            "organization `{org}` is placed on shard {}, which is not configured",
            placement.shard
        )
    })?;
    Ok(shard.url.expose_secret().to_owned())
}

/// The anchor step, when it runs, on the tenant's database `url`.
async fn anchors(
    config: &Config,
    url: &str,
    log: &rustdrive_postgres::PgAuditLog,
    tenant: TenantId,
    requested: Option<bool>,
) -> anyhow::Result<Option<AnchorReport>> {
    let db = Database::connect_lazy(&DbSettings {
        url: url.to_owned(),
        max_connections: 2,
    })?;
    let uow = wiring::postgres::unit_of_work(&db);
    let arweave = wiring::publishing::arweave(config)?;
    Ok(anchor_step(&*uow, log, arweave.as_deref(), tenant, requested).await?)
}

/// Exit 1 for any failure, naming the sequence; [`AnchorsUnchecked`] (3) when only the anchors
/// could not be checked.
fn outcome(report: &VerifyReport) -> anyhow::Result<()> {
    if let Some(seq) = report.first_failed_seq {
        bail!("audit chain verification failed at seq {seq}");
    }
    let Some(anchors) = &report.anchors else {
        return Ok(());
    };
    match anchors.status() {
        AnchorStatus::Ok => Ok(()),
        AnchorStatus::Unchecked => Err(AnchorsUnchecked.into()),
        AnchorStatus::Failed => {
            let seqs = failed_seqs(anchors);
            bail!("audit anchor verification failed at seq {seqs}")
        }
    }
}

/// The sequences of failed anchors, in order: `5, 10`.
fn failed_seqs(anchors: &AnchorReport) -> String {
    let mut seqs: Vec<i64> = anchors
        .mismatched
        .iter()
        .chain(&anchors.missing)
        .copied()
        .collect();
    seqs.sort_unstable();
    seqs.dedup();
    let seqs: Vec<String> = seqs.iter().map(ToString::to_string).collect();
    seqs.join(", ")
}

/// The command's report, as documented in `docs/audit.md`.
fn render(tenant: &str, report: &VerifyReport) -> String {
    let mut out = String::new();
    let _ = match report.first_failed_seq {
        None => writeln!(out, "audit chain of tenant {tenant}: OK"),
        Some(seq) => writeln!(out, "audit chain of tenant {tenant}: FAILED at seq {seq}"),
    };
    if let Some(reason) = &report.reason {
        let _ = writeln!(out, "reason: {reason}");
    }
    let through = report
        .checked_through
        .map_or_else(|| "none".to_owned(), |s| s.to_string());
    let _ = writeln!(
        out,
        "entries checked: {} (through seq {through})",
        report.entries_checked
    );
    let _ = writeln!(out, "checkpoints checked: {}", report.checkpoints_checked);
    if let Some(anchors) = &report.anchors {
        let _ = writeln!(out, "{}", render_anchors(anchors));
    }
    out
}

fn render_anchors(anchors: &AnchorReport) -> String {
    let checked = anchors.checked;
    match anchors.status() {
        AnchorStatus::Ok => format!("anchors: OK ({checked} checked)"),
        AnchorStatus::Unchecked => format!("anchors: UNCHECKED ({UNCHECKED_CAUSES})"),
        AnchorStatus::Failed => {
            let mut line = format!("anchors: FAILED ({checked} checked)");
            for (label, seqs) in [
                ("not matching their checkpoint", &anchors.mismatched),
                ("missing on Arweave", &anchors.missing),
            ] {
                if !seqs.is_empty() {
                    let seqs: Vec<String> = seqs.iter().map(ToString::to_string).collect();
                    let _ = write!(line, "; {label}: seq {}", seqs.join(", "));
                }
            }
            line
        }
    }
}

#[allow(clippy::print_stdout, reason = "the command prints its report")]
fn print_stdout(text: &str) {
    print!("{text}");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The outputs `docs/audit.md` shows; the doc test below keeps them in sync.
    const INTACT: &str = "\
audit chain of tenant org-acme: OK
entries checked: 1204 (through seq 1204)
checkpoints checked: 2
";

    const TAMPERED: &str = "\
audit chain of tenant org-acme: FAILED at seq 734
reason: entry hash does not match its content
entries checked: 733 (through seq 733)
checkpoints checked: 0
";

    const ANCHORED: &str = "\
audit chain of tenant org-acme: OK
entries checked: 1204 (through seq 1204)
checkpoints checked: 2
anchors: OK (2 checked)
";

    const ANCHOR_FAILED: &str = "\
audit chain of tenant org-acme: OK
entries checked: 1204 (through seq 1204)
checkpoints checked: 2
anchors: FAILED (2 checked); not matching their checkpoint: seq 1000
";

    const UNCHECKED: &str = "\
audit chain of tenant org-acme: OK
entries checked: 1204 (through seq 1204)
checkpoints checked: 2
anchors: UNCHECKED (Arweave gateway unreachable, arweave.mode off, or no wallet address)
";

    fn intact(anchors: Option<AnchorReport>) -> VerifyReport {
        VerifyReport {
            entries_checked: 1204,
            checkpoints_checked: 2,
            checked_through: Some(1204),
            anchors,
            ..VerifyReport::default()
        }
    }

    fn mismatched() -> AnchorReport {
        AnchorReport {
            checked: 2,
            mismatched: vec![1000],
            ..AnchorReport::default()
        }
    }

    #[test]
    fn intact_chain_report() {
        assert_eq!(render("org-acme", &intact(None)), INTACT);
        assert!(outcome(&intact(None)).is_ok());
    }

    #[test]
    fn tampered_chain_report() {
        let report = VerifyReport {
            entries_checked: 733,
            checkpoints_checked: 0,
            checked_through: Some(733),
            first_failed_seq: Some(734),
            reason: Some("entry hash does not match its content".into()),
            anchors: Some(AnchorReport::unreachable()),
        };
        let mut without_anchors = report.clone();
        without_anchors.anchors = None;
        assert_eq!(render("org-acme", &without_anchors), TAMPERED);
        // A chain failure exits 1 even when the anchors are unchecked.
        let err = outcome(&report).unwrap_err();
        assert!(exit_status(&err).is_none());
        assert_eq!(
            err.to_string(),
            "audit chain verification failed at seq 734"
        );
    }

    #[test]
    fn anchor_reports_and_exit_statuses() {
        let ok = AnchorReport {
            checked: 2,
            ..AnchorReport::default()
        };
        assert_eq!(render("org-acme", &intact(Some(ok.clone()))), ANCHORED);
        assert!(outcome(&intact(Some(ok))).is_ok());

        let failed = intact(Some(mismatched()));
        assert_eq!(render("org-acme", &failed), ANCHOR_FAILED);
        let err = outcome(&failed).unwrap_err();
        assert!(exit_status(&err).is_none(), "a failure exits 1");
        assert_eq!(
            err.to_string(),
            "audit anchor verification failed at seq 1000"
        );

        let unchecked = intact(Some(AnchorReport::unreachable()));
        assert_eq!(render("org-acme", &unchecked), UNCHECKED);
        let err = outcome(&unchecked).unwrap_err();
        assert_eq!(exit_status(&err), Some(ExitCode::from(3)));
    }

    #[test]
    fn missing_and_mismatched_anchors_are_named_in_order() {
        let anchors = AnchorReport {
            checked: 3,
            mismatched: vec![10, 5],
            missing: vec![5, 15],
            unchecked: false,
        };
        assert_eq!(failed_seqs(&anchors), "5, 10, 15");
        assert_eq!(
            render_anchors(&anchors),
            "anchors: FAILED (3 checked); not matching their checkpoint: seq 10, 5; \
             missing on Arweave: seq 5, 15"
        );
    }

    #[test]
    fn the_anchor_flags_override_the_setting() {
        let args = |anchors, no_anchors| VerifyArgs {
            tenant: "org-acme".into(),
            from: None,
            anchors,
            no_anchors,
        };
        assert_eq!(args(false, false).anchors(), None);
        assert_eq!(args(true, false).anchors(), Some(true));
        assert_eq!(args(false, true).anchors(), Some(false));
    }

    #[test]
    fn the_documented_output_matches() {
        let doc = include_str!("../../../../../docs/audit.md");
        for (name, output) in [
            ("intact", INTACT),
            ("tampered", TAMPERED),
            ("anchored", ANCHORED),
            ("anchor-failed", ANCHOR_FAILED),
            ("unchecked", UNCHECKED),
        ] {
            assert!(
                doc.contains(output),
                "docs/audit.md lacks the {name} report"
            );
        }
    }
}
