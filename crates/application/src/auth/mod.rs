//! From a bearer token to a [`RequestContext`]: verify the token ([`AuthPort`]), pick the
//! tenant, compute roles and permissions, and resolve (lazily provision) the tenant.
//!
//! Install permissions (tui-console K11) are computed apart from the tenant's grants: only in
//! the configured operator organization, only for its members, and never from a role
//! ([`install_permissions`]).
//!
//! The HTTP extractor calls a [`RequestAuthenticator`]; [`Authenticator`] is the production one.

pub mod permissions;
pub mod roles;

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{InstallPermission, OrgId, Role, SubjectId, TenantId};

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
    /// `operator.org_id` when the operator API is enabled; `None` grants no install
    /// permission to anyone.
    operator_org: Option<OrgId>,
}

/// How long a client should wait before retrying with a refreshed token.
const ROLE_CLAIMS_RETRY: Duration = Duration::from_secs(1);

impl Authenticator {
    pub fn new(tokens: Arc<dyn AuthPort>, tenants: Arc<dyn TenantResolver>) -> Self {
        Self {
            tokens,
            tenants,
            operator_org: None,
        }
    }

    /// Grants install permissions held in `org`, the operator organization (K11.3). Only an
    /// enabled operator API calls this.
    #[must_use]
    pub fn with_operator_org(mut self, org: OrgId) -> Self {
        self.operator_org = Some(org);
        self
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
        let install_permissions = install_permissions(&identity, self.operator_org.as_ref());
        let mut permissions = roles::permissions_for(&grants.roles);
        permissions.extend(grants.permissions);
        Ok(RequestContext {
            tenant,
            subject: identity.subject,
            roles: grants.roles,
            permissions,
            install_permissions,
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

/// The install permissions `identity` holds in `operator_org` (K11.3): none without an
/// operator organization, none unless the subject is a member of it (`orgs` or the primary
/// organization), and otherwise those its permission claims name for that organization
/// ([`effective_grants`]). The organization the request selected plays no part, and no role
/// ever contributes one.
pub fn install_permissions(
    identity: &Identity,
    operator_org: Option<&OrgId>,
) -> BTreeSet<InstallPermission> {
    let Some(org) = operator_org else {
        return BTreeSet::new();
    };
    let member = identity.orgs.contains(org) || identity.primary_org.as_ref() == Some(org);
    if !member {
        return BTreeSet::new();
    }
    effective_grants(identity, org).install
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
                    ..Grants::default()
                },
            )]),
            global_grants: Some(Grants {
                roles: [Role::Member].into(),
                permissions: [Permission::AdminJobs].into(),
                ..Grants::default()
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

    fn operator_identity() -> Identity {
        let mut id = identity();
        id.org_grants.insert(
            OrgId::new("ops"),
            Grants {
                install: [InstallPermission::OperatorRead].into(),
                ..Grants::default()
            },
        );
        id.orgs.insert(OrgId::new("ops"));
        id
    }

    #[test]
    fn install_permissions_count_only_in_the_operator_org_for_its_members() {
        let ops = OrgId::new("ops");
        let id = operator_identity();
        assert_eq!(
            install_permissions(&id, Some(&ops)),
            [InstallPermission::OperatorRead].into()
        );
        assert!(
            install_permissions(&id, None).is_empty(),
            "no operator organization configured"
        );
        assert!(
            install_permissions(&id, Some(&OrgId::new("A"))).is_empty(),
            "another organization is not the operator organization"
        );
        let mut outsider = id.clone();
        outsider.orgs.remove(&ops);
        assert!(
            install_permissions(&outsider, Some(&ops)).is_empty(),
            "a claim keyed by the operator organization does not count for a non-member"
        );
    }

    #[test]
    fn a_holder_in_another_org_gets_no_install_permission() {
        let mut id = identity();
        id.org_grants.insert(
            OrgId::new("B"),
            Grants {
                roles: [Role::Admin].into(),
                install: [InstallPermission::OperatorRead].into(),
                ..Grants::default()
            },
        );
        assert!(install_permissions(&id, Some(&OrgId::new("ops"))).is_empty());
    }

    fn authenticator(id: Identity, operator: Option<&str>) -> Authenticator {
        let port = Arc::new(crate::fakes::FakeAuthPort::default());
        port.insert("t", id);
        let tenants = Arc::new(crate::fakes::FakeTenantResolver::default());
        let auth = Authenticator::new(port, tenants);
        match operator {
            Some(org) => auth.with_operator_org(OrgId::new(org)),
            None => auth,
        }
    }

    fn request(tenant: Option<&str>) -> AuthRequest {
        AuthRequest {
            bearer: Some("t".into()),
            tenant: tenant.map(str::to_owned),
            request_id: None,
        }
    }

    #[tokio::test]
    async fn the_context_carries_the_operator_grant_whatever_tenant_is_selected() {
        let auth = authenticator(operator_identity(), Some("ops"));
        for tenant in [None, Some("B"), Some("ops")] {
            let ctx = auth.authenticate(&request(tenant)).await.unwrap();
            assert!(
                ctx.has_install_permission(InstallPermission::OperatorRead),
                "{tenant:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_disabled_operator_api_never_grants_the_permission() {
        let auth = authenticator(operator_identity(), None);
        let ctx = auth.authenticate(&request(Some("ops"))).await.unwrap();
        assert!(ctx.install_permissions.is_empty());
    }

    #[tokio::test]
    async fn missing_role_claims_stay_503_for_an_operator() {
        let mut id = operator_identity();
        id.role_claims_present = false;
        let auth = authenticator(id, Some("ops"));
        let err = auth.authenticate(&request(None)).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::RoleClaimsMissing);
        assert!(err.retry_after().is_some());
    }

    #[test]
    fn the_global_claims_count_for_a_primary_operator_org() {
        let mut id = identity();
        id.primary_org = Some(OrgId::new("ops"));
        id.org_grants.clear();
        id.global_grants = Some(Grants {
            install: [InstallPermission::OperatorRead].into(),
            ..Grants::default()
        });
        assert_eq!(
            install_permissions(&id, Some(&OrgId::new("ops"))),
            [InstallPermission::OperatorRead].into()
        );
    }
}
