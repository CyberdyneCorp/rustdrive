//! Token verification (adapter: `crates/adapters/auth-pyloros`).
//!
//! The adapter verifies the bearer token (JWKS, introspection fallback) and maps claims to an
//! [`Identity`]: role names lose the roles-client prefix, unknown roles, permissions and scopes
//! are dropped. Picking the tenant and building the
//! [`RequestContext`](crate::context::RequestContext) happens in [`crate::auth`].

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use async_trait::async_trait;
use rustdrive_domain::{InstallPermission, OrgId, Permission, Role, Scope, SubjectId};

use crate::error::AppError;

/// Roles and permissions for one organization (or the global claims).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Grants {
    pub roles: BTreeSet<Role>,
    pub permissions: BTreeSet<Permission>,
    /// Install permissions named in the permission claims. They count only in the operator
    /// organization ([`crate::auth::Authenticator`]); roles never contribute any.
    pub install: BTreeSet<InstallPermission>,
}

/// A verified token's claims, mapped to product types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub subject: SubjectId,
    /// `org.id`: the default tenant.
    pub primary_org: Option<OrgId>,
    /// `orgs`: organizations the subject may select with `X-Rustdrive-Tenant`.
    pub orgs: BTreeSet<OrgId>,
    /// `org_roles` / `org_permissions`, per organization.
    pub org_grants: BTreeMap<OrgId, Grants>,
    /// `roles` / `permissions`: fallback for the primary organization only.
    pub global_grants: Option<Grants>,
    pub scopes: BTreeSet<Scope>,
    /// `false` when the token carries none of the role claims, which Pyloros does when its role
    /// lookup failed. The caller then gets 503, never "no roles".
    pub role_claims_present: bool,
}

#[async_trait]
pub trait AuthPort: Send + Sync + fmt::Debug {
    /// Verifies `bearer` (the token without the `Bearer ` prefix). Fails with
    /// `unauthenticated` for a missing, expired, foreign or badly signed token, and with
    /// `unavailable` when the issuer cannot be reached and no cached key applies.
    async fn verify(&self, bearer: &str) -> Result<Identity, AppError>;
}
