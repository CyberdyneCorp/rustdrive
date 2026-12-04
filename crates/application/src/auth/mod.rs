//! From a bearer token to a [`RequestContext`]: verify the token ([`AuthPort`]), pick the
//! tenant, compute roles and permissions, and resolve (lazily provision) the tenant.
//!
//! The HTTP extractor calls a [`RequestAuthenticator`]; [`Authenticator`] is the production one.

pub mod permissions;
pub mod roles;

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{OrgId, Role, SubjectId, TenantId};

use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::ports::auth::{AuthPort, Grants, Identity};

/// What the interface extracted from the request.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct AuthRequest {
    /// The token after `Bearer `.
    pub bearer: Option<String>,
    /// `X-Rustdrive-Tenant`: an organization ID from the token's `orgs`.
    pub tenant: Option<String>,
    pub request_id: Option<String>,
}

impl fmt::Debug for AuthRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthRequest")
            .field("bearer", &self.bearer.as_ref().map(|_| "[redacted]"))
            .field("tenant", &self.tenant)
            .field("request_id", &self.request_id)
            .finish()
    }
}

#[async_trait]
pub trait RequestAuthenticator: Send + Sync + fmt::Debug {
    async fn authenticate(&self, request: &AuthRequest) -> Result<RequestContext, AppError>;
}

/// The caller as known before the tenant is resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    pub org: OrgId,
    pub subject: SubjectId,
    pub roles: BTreeSet<Role>,
}

/// Maps an organization to its tenant, creating the tenant (and the caller's personal drive,
/// unless the caller is only a guest) on first use. Implemented by the tenancy use case.
#[async_trait]
pub trait TenantResolver: Send + Sync + fmt::Debug {
    async fn resolve(&self, caller: &Caller) -> Result<TenantId, AppError>;
}

/// The production [`RequestAuthenticator`].
#[derive(Debug, Clone)]
pub struct Authenticator {
    tokens: Arc<dyn AuthPort>,
    tenants: Arc<dyn TenantResolver>,
}

/// How long a client should wait before retrying with a refreshed token.
const ROLE_CLAIMS_RETRY: Duration = Duration::from_secs(1);

impl Authenticator {
    pub fn new(tokens: Arc<dyn AuthPort>, tenants: Arc<dyn TenantResolver>) -> Self {
        Self { tokens, tenants }
    }
}

#[async_trait]
impl RequestAuthenticator for Authenticator {
    async fn authenticate(&self, request: &AuthRequest) -> Result<RequestContext, AppError> {
        let bearer = request.bearer.as_deref().ok_or_else(|| {
            AppError::new(ErrorCode::Unauthenticated, "a bearer token is required")
        })?;
        let identity = self.tokens.verify(bearer).await?;
        if !identity.role_claims_present {
            return Err(AppError::new(
                ErrorCode::RoleClaimsMissing,
                "the token carries no role claims; refresh the token and retry",
            )
            .with_retry_after(ROLE_CLAIMS_RETRY));
        }
        let org = select_org(&identity, request.tenant.as_deref())?;
        let grants = effective_grants(&identity, &org);
        let caller = Caller {
            org,
            subject: identity.subject.clone(),
            roles: grants.roles.clone(),
        };
        let tenant = self.tenants.resolve(&caller).await?;
        let mut permissions = roles::permissions_for(&grants.roles);
        permissions.extend(grants.permissions);
        Ok(RequestContext {
            tenant,
            subject: identity.subject,
            roles: grants.roles,
            permissions,
            scopes: identity.scopes,
            request_id: request.request_id.clone(),
        })
    }
}

/// The organization the request runs in: the `X-Rustdrive-Tenant` selection if it is one of
/// the token's organizations, else the primary organization.
pub fn select_org(identity: &Identity, requested: Option<&str>) -> Result<OrgId, AppError> {
    match requested {
        Some(wanted) => {
            let wanted = OrgId::new(wanted);
            let member =
                identity.orgs.contains(&wanted) || identity.primary_org == Some(wanted.clone());
            if member {
                Ok(wanted)
            } else {
                // Same answer whether or not the organization exists.
                Err(AppError::forbidden(
                    "the selected organization is not one of the token's organizations",
                ))
            }
        }
        None => identity.primary_org.clone().ok_or_else(|| {
            AppError::new(
                ErrorCode::MissingOrg,
                "the token names no organization; select one with X-Rustdrive-Tenant",
            )
        }),
    }
}

/// `org_roles` / `org_permissions` for `org`, falling back to the global claims for the
/// primary organization only.
pub fn effective_grants(identity: &Identity, org: &OrgId) -> Grants {
    if let Some(grants) = identity.org_grants.get(org) {
        return grants.clone();
    }
    if identity.primary_org.as_ref() == Some(org) {
        return identity.global_grants.clone().unwrap_or_default();
    }
    Grants::default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    use rustdrive_domain::{Permission, Scope};

    fn identity() -> Identity {
        Identity {
            subject: SubjectId::new("alice"),
            primary_org: Some(OrgId::new("A")),
            orgs: [OrgId::new("A"), OrgId::new("B")].into(),
            org_grants: BTreeMap::from([(
                OrgId::new("B"),
                Grants {
                    roles: [Role::Admin].into(),
                    permissions: BTreeSet::new(),
                },
            )]),
            global_grants: Some(Grants {
                roles: [Role::Member].into(),
                permissions: [Permission::AdminJobs].into(),
            }),
            scopes: [Scope::Read].into(),
            role_claims_present: true,
        }
    }

    #[test]
    fn primary_org_is_the_default() {
        assert_eq!(select_org(&identity(), None).unwrap(), OrgId::new("A"));
    }

    #[test]
    fn a_listed_org_can_be_selected() {
        assert_eq!(select_org(&identity(), Some("B")).unwrap(), OrgId::new("B"));
    }

    #[test]
    fn an_unlisted_org_is_forbidden() {
        let err = select_org(&identity(), Some("C")).unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden);
    }

    #[test]
    fn no_org_at_all_is_missing_org() {
        let mut id = identity();
        id.primary_org = None;
        let err = select_org(&id, None).unwrap_err();
        assert_eq!(err.code(), ErrorCode::MissingOrg);
    }

    #[test]
    fn per_org_grants_win_and_globals_apply_to_the_primary_org_only() {
        let id = identity();
        assert_eq!(
            effective_grants(&id, &OrgId::new("B")).roles,
            [Role::Admin].into()
        );
        let primary = effective_grants(&id, &OrgId::new("A"));
        assert_eq!(primary.roles, [Role::Member].into());
        assert!(primary.permissions.contains(&Permission::AdminJobs));
        assert_eq!(effective_grants(&id, &OrgId::new("Z")), Grants::default());
    }
}
