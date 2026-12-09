//! Admin: audit-log verification (`POST /v1/admin/audit/verify`).

use rustdrive_client::Client;
use rustdrive_client::types::admin::{VerifyAuditReport, VerifyAuditRequest};

use crate::remote::{AuditReport, RemoteResult};

/// [`crate::remote::Remote::verify_audit`]: verifies the whole chain. The server answers 403
/// without `drive.admin.audit`.
pub async fn verify_audit(client: &Client) -> RemoteResult<AuditReport> {
    let report = client.verify_audit(&VerifyAuditRequest::default()).await?;
    Ok(report_of(report))
}

fn report_of(report: VerifyAuditReport) -> AuditReport {
    AuditReport {
        ok: report.ok,
        entries_checked: report.entries_checked,
        checkpoints_checked: report.checkpoints_checked,
        checked_through: report.checked_through,
        first_failed_seq: report.first_failed_seq,
        reason: report.reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::RemoteError;
    use crate::remote::http::test_server::{ADMIN, MEMBER, client, serve};

    #[tokio::test]
    async fn an_admin_verifies_the_log() {
        let (_world, base) = serve().await;
        let report = verify_audit(&client(&base, ADMIN)).await.unwrap();
        assert!(report.ok, "{report:?}");
        assert_eq!(report.first_failed_seq, None);
    }

    #[tokio::test]
    async fn a_member_is_refused_by_the_server() {
        let (_world, base) = serve().await;
        let refused = verify_audit(&client(&base, MEMBER)).await;
        assert!(
            matches!(refused, Err(RemoteError::Forbidden { .. })),
            "{refused:?}"
        );
    }

    #[test]
    fn a_failure_keeps_its_sequence_and_reason() {
        let report = report_of(VerifyAuditReport {
            ok: false,
            entries_checked: 41,
            checkpoints_checked: 2,
            checked_through: Some(41),
            first_failed_seq: Some(42),
            reason: Some("hash mismatch".into()),
            anchors: None,
        });
        assert_eq!(
            report,
            AuditReport {
                ok: false,
                entries_checked: 41,
                checkpoints_checked: 2,
                checked_through: Some(41),
                first_failed_seq: Some(42),
                reason: Some("hash mismatch".into()),
            }
        );
    }
}
