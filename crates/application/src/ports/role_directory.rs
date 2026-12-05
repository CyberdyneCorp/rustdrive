//! A user's product roles, looked up without a token (decision C2 of D-4a.6).
//!
//! An OAuth token carries the caller's roles; an access key or app password does not, so the
//! credential authenticator asks Pyloros for them (the service client's `roles:read`, cached
//! 60 s per tenant and subject). An unreachable directory is 503 `unavailable`, never "no
//! roles": authorization never fails open, nor shut on an outage.

use std::collections::BTreeSet;
use std::fmt;

use async_trait::async_trait;
use rustdrive_domain::{Permission, Role, SubjectId, TenantId};

use crate::error::AppError;

/// The roles and effective permissions of one user in one tenant.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RoleGrant {
    pub roles: BTreeSet<Role>,
    /// Role table ∪ the tenant's `org_permissions` (decision A4).
    pub permissions: BTreeSet<Permission>,
}

impl RoleGrant {
    /// `roles` with the permissions the role table gives them.
    pub fn of_roles(roles: impl IntoIterator<Item = Role>) -> Self {
        let roles: BTreeSet<Role> = roles.into_iter().collect();
        Self {
            permissions: crate::auth::roles::permissions_for(&roles),
            roles,
        }
    }
}

#[async_trait]
pub trait RoleDirectory: Send + Sync + fmt::Debug {
    /// `subject`'s roles in `tenant`. Fails with `unavailable` when the directory cannot be
    /// asked; a user without any role gets an empty grant.
    async fn roles_of(&self, tenant: TenantId, subject: &SubjectId) -> Result<RoleGrant, AppError>;
}
