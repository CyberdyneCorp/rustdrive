//! `audit verify`: the server verifies the organization's audit chain
//! (`POST /v1/admin/audit/verify`, needs `drive.admin.audit`; 403 is exit 4). A broken chain
//! prints the report and exits 6 naming the first bad sequence number.

use rustdrive_client::types::admin::{VerifyAuditReport, VerifyAuditRequest};

use crate::args::{AuditCommand, AuditVerifyArgs};
use crate::exit::{Exit, Failure};
use crate::output::Io;
use crate::pretty::{self, Span};
use crate::session::Context;

pub async fn run(command: AuditCommand, ctx: Context<'_>, io: &mut Io<'_>) -> Result<(), Failure> {
    match command {
        AuditCommand::Verify(args) => verify(args, ctx, io).await,
    }
}

async fn verify(args: AuditVerifyArgs, ctx: Context<'_>, io: &mut Io<'_>) -> Result<(), Failure> {
    let from = args
        .from
        .map(i64::try_from)
        .transpose()
        .map_err(|_| Failure::new(Exit::Usage, "--from is too large"))?;
    let remote = ctx.connect().await?;
    let report = remote
        .client
        .verify_audit(&VerifyAuditRequest {
            from,
            anchors: None,
        })
        .await?;
    ctx.output.show(io, &report, render, styled)?;
    match verdict(&report) {
        Some(failure) => Err(failure),
        None => Ok(()),
    }
}

fn render(report: &VerifyAuditReport) -> String {
    format!("audit chain {}: {}", state(report), details(report))
}

/// The verdict in green or red.
fn styled(report: &VerifyAuditReport) -> Option<String> {
    pretty::line(vec![
        Span::plain("audit chain "),
        Span::status(state(report)),
        Span::plain(": "),
        Span::muted(details(report)),
    ])
}

fn state(report: &VerifyAuditReport) -> &'static str {
    if report.ok { "verified" } else { "FAILED" }
}

fn details(report: &VerifyAuditReport) -> String {
    let through = report
        .checked_through
        .map_or_else(|| "nothing".to_owned(), |seq| format!("seq {seq}"));
    format!(
        "{} entries and {} checkpoints checked, through {through}",
        report.entries_checked, report.checkpoints_checked
    )
}

/// Exit 6 for a broken chain, naming the first bad sequence and the server's reason.
fn verdict(report: &VerifyAuditReport) -> Option<Failure> {
    if report.ok {
        return None;
    }
    let at = report
        .first_failed_seq
        .map_or_else(String::new, |seq| format!(" at seq {seq}"));
    let reason = report
        .reason
        .as_deref()
        .map_or_else(String::new, |r| format!(": {r}"));
    Some(Failure::new(
        Exit::VerificationFailed,
        format!("audit chain verification failed{at}{reason}"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(ok: bool, failed: Option<i64>) -> VerifyAuditReport {
        VerifyAuditReport {
            ok,
            entries_checked: 3,
            checkpoints_checked: 1,
            checked_through: Some(3),
            first_failed_seq: failed,
            reason: failed.map(|_| "entry hash mismatch".to_owned()),
            anchors: None,
        }
    }

    #[test]
    fn an_intact_chain_passes() {
        assert_eq!(verdict(&report(true, None)), None);
        assert_eq!(
            render(&report(true, None)),
            "audit chain verified: 3 entries and 1 checkpoints checked, through seq 3"
        );
    }

    #[test]
    fn a_broken_chain_is_exit_6_naming_the_sequence() {
        let failure = verdict(&report(false, Some(1042))).unwrap();
        assert_eq!(failure.exit.code(), 6);
        assert_eq!(
            failure.message,
            "audit chain verification failed at seq 1042: entry hash mismatch"
        );
    }

    #[test]
    fn the_verdict_is_green_or_red() {
        let ok = styled(&report(true, None)).unwrap();
        assert_eq!(
            crate::pretty::visible(&ok),
            "audit chain [1;32]verified[/]: [2]3 entries and 1 checkpoints checked, through seq 3[/]"
        );
        let failed = styled(&report(false, Some(2))).unwrap();
        assert!(
            crate::pretty::visible(&failed).contains("[1;31]FAILED[/]"),
            "{failed:?}"
        );
    }
}
