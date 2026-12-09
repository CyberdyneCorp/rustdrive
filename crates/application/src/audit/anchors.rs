//! Verification of checkpoint anchors on Arweave (phase 6, decision C14).
//!
//! Anchors are discovered on the gateway by GraphQL (the `App-Name: Rustdrive`,
//! `Type: audit-checkpoint` and `Tenant` tags, and the installation wallet as owner), never
//! from `audit_anchors`, so deleting local rows cannot hide them. Each anchor found must match
//! the local checkpoint of its `Seq` (head hash and signature); a confirmed local anchor the
//! gateway does not return is `missing`; an unreachable gateway makes the report `unchecked`,
//! which the CLI turns into exit status 3.
//!
//! Wave 1 fixes the report's shape; W2-ANCHOR implements `verify_anchors` (task 4.3).

use rustdrive_domain::TenantId;

use crate::error::AppError;
use crate::ports::{ArweavePort, AuditLog};

/// What the anchor step of `audit verify` found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AnchorReport {
    /// Anchors found on the gateway and compared with their local checkpoint.
    pub checked: u64,
    /// Checkpoint sequence numbers whose anchor does not match the local checkpoint.
    pub mismatched: Vec<i64>,
    /// Checkpoints anchored locally (confirmed) that the gateway does not return.
    pub missing: Vec<i64>,
    /// The gateway could not be reached: nothing was checked, and nothing passed.
    pub unchecked: bool,
}

/// The status `POST /v1/admin/audit/verify` reports for the anchor step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorStatus {
    Ok,
    Failed,
    Unchecked,
}

impl AnchorStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            AnchorStatus::Ok => "ok",
            AnchorStatus::Failed => "failed",
            AnchorStatus::Unchecked => "unchecked",
        }
    }
}

impl AnchorReport {
    /// `unchecked` wins: an unreachable gateway is never reported as a pass or a failure.
    pub fn status(&self) -> AnchorStatus {
        if self.unchecked {
            AnchorStatus::Unchecked
        } else if self.mismatched.is_empty() && self.missing.is_empty() {
            AnchorStatus::Ok
        } else {
            AnchorStatus::Failed
        }
    }
}

/// Checks `tenant`'s anchors on the gateway against its local checkpoints.
#[allow(
    clippy::unused_async,
    reason = "the wave-1 stub; W2-ANCHOR's implementation awaits the gateway"
)]
pub async fn verify_anchors(
    arweave: &dyn ArweavePort,
    log: &dyn AuditLog,
    tenant: TenantId,
) -> Result<AnchorReport, AppError> {
    let _ = (arweave, log, tenant);
    Err(AppError::not_implemented("anchor verification"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchecked_is_never_ok_or_failed() {
        let ok = AnchorReport {
            checked: 2,
            ..AnchorReport::default()
        };
        assert_eq!(ok.status(), AnchorStatus::Ok);
        let failed = AnchorReport {
            mismatched: vec![7],
            ..ok.clone()
        };
        assert_eq!(failed.status().as_str(), "failed");
        let unchecked = AnchorReport {
            unchecked: true,
            ..failed
        };
        assert_eq!(unchecked.status().as_str(), "unchecked");
    }
}
