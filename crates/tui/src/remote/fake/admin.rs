//! Audit verification in the fake: it returns the report a test set, or a passing one.

use super::{FakeRemote, Inner};
use crate::remote::AuditReport;

impl FakeRemote {
    /// Makes audit verification return `report` (by default it passes).
    pub fn set_audit_report(&self, report: AuditReport) {
        self.lock().audit = Some(report);
    }
}

pub(super) fn report(inner: &Inner) -> AuditReport {
    inner.audit.clone().unwrap_or(AuditReport {
        ok: true,
        ..AuditReport::default()
    })
}

#[cfg(test)]
mod tests {
    use crate::remote::fake::FakeRemote;
    use crate::remote::{AuditReport, DriveRemote};

    #[tokio::test]
    async fn passes_until_a_test_sets_a_failure() {
        let fake = FakeRemote::demo();
        assert!(fake.verify_audit().await.unwrap().ok);
        let failed = AuditReport {
            first_failed_seq: Some(42),
            ..AuditReport::default()
        };
        fake.set_audit_report(failed.clone());
        assert_eq!(fake.verify_audit().await.unwrap(), failed);
    }
}
