//! Where a tenant's plan comes from (quotas Q3, Q4): the entitlements of its organization for
//! the configured product, read by the `quotas.plan_sync` singleton, never on a request path.
//!
//! Two adapters: Pyloros' entitlement directory (`quotas.plan_source = "pyloros"`,
//! `adapters/auth-pyloros` `entitlements.rs`) and the plan an operator recorded with
//! `rustdrive admin quota plan` ([`crate::quota::OperatorPlans`], the default). Both answer
//! the same records, so resolution ([`crate::quota::resolve`]) is identical.

use std::fmt;

use async_trait::async_trait;
use rustdrive_domain::{OrgId, PlanStatus, Timestamp};

/// One grant as the directory lists it (the fields the resolution reads).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entitlement {
    pub id: String,
    pub product_key: String,
    /// The plan name as granted; may be empty or name a plan missing from the plan table.
    pub plan: String,
    /// `active`, `revoked` or `expired`.
    pub status: String,
    /// The organization holding it; `None` for a user's personal grant.
    pub organization_id: Option<String>,
    /// The user holding it; `None` for an organization's grant.
    pub user_id: Option<String>,
    pub expires_at: Option<Timestamp>,
    pub revoked_at: Option<Timestamp>,
}

impl Entitlement {
    /// Whether the grant is `org`'s and current at `at` (Q2): active, not revoked, not expired.
    /// A personal grant never is, whatever its user.
    pub fn is_current_for(&self, org: &OrgId, at: Timestamp) -> bool {
        let owned = self.user_id.is_none() && self.organization_id.as_deref() == Some(org.as_str());
        owned
            && self.status == "active"
            && self.revoked_at.is_none()
            && self.expires_at.is_none_or(|expires| expires > at)
    }
}

/// Why the directory could not answer. Every one keeps the tenant's cached plan (Q6).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DirectoryError {
    /// The directory refused the credential (401, 403): Pyloros v0.1.0 refuses a service
    /// client's token (Q4).
    #[error("the entitlement directory refused the credential: {0}")]
    Unauthorized(String),
    /// Connection error, 429, 5xx or an unreadable answer.
    #[error("the entitlement directory is unavailable: {0}")]
    Unavailable(String),
    /// No answer within `quotas.sync_timeout_ms`.
    #[error("the entitlement directory did not answer in time")]
    Timeout,
}

impl DirectoryError {
    /// The `reason` label of `rustdrive_quota_plan_sync_failures_total`.
    pub fn reason(&self) -> &'static str {
        match self {
            Self::Unauthorized(_) => "unauthorized",
            Self::Unavailable(_) => "unavailable",
            Self::Timeout => "timeout",
        }
    }

    /// Every reason, for registering the counter at zero.
    pub const REASONS: [&'static str; 3] = ["unauthorized", "unavailable", "timeout"];
}

#[async_trait]
pub trait EntitlementDirectory: Send + Sync + fmt::Debug {
    /// The status a plan resolved from this source gets: [`PlanStatus::Entitled`] (Pyloros)
    /// or [`PlanStatus::Operator`] (recorded by an operator).
    fn source(&self) -> PlanStatus;

    /// The entitlements of organization `org` for product `product_key`, every page.
    async fn organization_entitlements(
        &self,
        org: &OrgId,
        product_key: &str,
    ) -> Result<Vec<Entitlement>, DirectoryError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    fn grant() -> Entitlement {
        Entitlement {
            id: "e1".into(),
            product_key: "rustdrive".into(),
            plan: "pro".into(),
            status: "active".into(),
            organization_id: Some("org-a".into()),
            user_id: None,
            expires_at: None,
            revoked_at: None,
        }
    }

    #[test]
    fn only_an_active_unexpired_organization_grant_is_current() {
        let org = OrgId::new("org-a");
        let at = datetime!(2026-12-15 12:00 UTC);
        assert!(grant().is_current_for(&org, at));
        assert!(!grant().is_current_for(&OrgId::new("org-b"), at));
        let personal = Entitlement {
            user_id: Some("u1".into()),
            ..grant()
        };
        assert!(!personal.is_current_for(&org, at), "a personal grant");
        let revoked = Entitlement {
            status: "revoked".into(),
            revoked_at: Some(at),
            ..grant()
        };
        assert!(!revoked.is_current_for(&org, at));
        let expired = Entitlement {
            expires_at: Some(at),
            ..grant()
        };
        assert!(
            !expired.is_current_for(&org, at),
            "expires at the sync time"
        );
        let later = Entitlement {
            expires_at: Some(datetime!(2026-12-16 0:00 UTC)),
            ..grant()
        };
        assert!(later.is_current_for(&org, at));
        assert_eq!(DirectoryError::Timeout.reason(), "timeout");
    }
}
