//! `rustdrive admin audit verify [--from <seq>]` (task 11.3, W2-AUDIT).

use std::fmt::Write as _;

use anyhow::{anyhow, bail};
use clap::{Args, Subcommand};
use rustdrive_application::audit::{VerifyReport, verify_chain};
use rustdrive_application::ports::Clock;
use rustdrive_application::ports::clock::SystemClock;

use crate::config::Config;
use crate::wiring;

#[derive(Debug, Subcommand)]
pub enum AuditCommand {
    /// Re-compute a tenant's hash chain and check its signed checkpoints. Exits non-zero at
    /// the first entry that fails, naming its sequence number.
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
}

pub async fn run(config: &Config, command: AuditCommand) -> anyhow::Result<()> {
    match command {
        AuditCommand::Verify(args) => verify(config, &args).await,
    }
}

/// Reads through `database.url`: verification needs no write access.
async fn verify(config: &Config, args: &VerifyArgs) -> anyhow::Result<()> {
    let log = wiring::audit::connect(config.database_url(), 2)?;
    let kms = wiring::kms::kms(config);
    let tenant = log
        .resolve_tenant(&args.tenant)
        .await?
        .ok_or_else(|| anyhow!("no tenant for organization `{}`", args.tenant))?;
    let policy = config.audit_verify_policy();
    let from = args.from.unwrap_or(1);
    let report = verify_chain(&log, &*kms, &policy, tenant, from, SystemClock.now()).await?;
    print_stdout(&render(&args.tenant, &report));
    match report.first_failed_seq {
        Some(seq) => bail!("audit chain verification failed at seq {seq}"),
        None => Ok(()),
    }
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
    out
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

    #[test]
    fn intact_chain_report() {
        let report = VerifyReport {
            entries_checked: 1204,
            checkpoints_checked: 2,
            checked_through: Some(1204),
            ..VerifyReport::default()
        };
        assert_eq!(render("org-acme", &report), INTACT);
    }

    #[test]
    fn tampered_chain_report() {
        let report = VerifyReport {
            entries_checked: 733,
            checkpoints_checked: 0,
            checked_through: Some(733),
            first_failed_seq: Some(734),
            reason: Some("entry hash does not match its content".into()),
            anchors: None,
        };
        assert_eq!(render("org-acme", &report), TAMPERED);
    }

    #[test]
    fn the_documented_output_matches() {
        let doc = include_str!("../../../../../docs/audit.md");
        assert!(
            doc.contains(INTACT),
            "docs/audit.md lacks the intact report"
        );
        assert!(
            doc.contains(TAMPERED),
            "docs/audit.md lacks the tampered report"
        );
    }
}
