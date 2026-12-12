use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use rustdrive_domain::{OrgId, TenantId};

use crate::auth::{AuthRequest, Caller, RequestAuthenticator, TenantResolver};
use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::ports::AuthPort;
use crate::ports::auth::Identity;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn unauthenticated() -> AppError {
    AppError::new(ErrorCode::Unauthenticated, "invalid token")
}

/// Accepts exactly the tokens registered with [`FakeAuthPort::insert`].
#[derive(Debug, Default)]
pub struct FakeAuthPort {
    tokens: Mutex<HashMap<String, Identity>>,
}

impl FakeAuthPort {
    pub fn insert(&self, token: &str, identity: Identity) {
        lock(&self.tokens).insert(token.to_owned(), identity);
    }
}

#[async_trait]
impl AuthPort for FakeAuthPort {
    async fn verify(&self, bearer: &str) -> Result<Identity, AppError> {
        lock(&self.tokens)
            .get(bearer)
            .cloned()
            .ok_or_else(unauthenticated)
    }
}

/// Maps organizations to tenants, creating a new tenant ID for an unknown organization and
/// counting how often each was resolved.
#[derive(Debug, Default)]
pub struct FakeTenantResolver {
    tenants: Mutex<HashMap<OrgId, TenantId>>,
}

impl FakeTenantResolver {
    pub fn insert(&self, org: &str, tenant: TenantId) {
        lock(&self.tenants).insert(OrgId::new(org), tenant);
    }
}

#[async_trait]
impl TenantResolver for FakeTenantResolver {
    async fn resolve(&self, caller: &Caller) -> Result<TenantId, AppError> {
        let mut tenants = lock(&self.tenants);
        let next = TenantId::from_uuid(uuid::Uuid::from_u128(0xF000 + tenants.len() as u128));
        Ok(*tenants.entry(caller.org.clone()).or_insert(next))
    }
}

/// Skips token verification: each registered token maps straight to a context. For interface
/// tests that are not about authentication.
#[derive(Debug, Default)]
pub struct FakeAuthenticator {
    contexts: Mutex<HashMap<String, RequestContext>>,
}

impl FakeAuthenticator {
    pub fn insert(&self, token: &str, ctx: RequestContext) {
        lock(&self.contexts).insert(token.to_owned(), ctx);
    }
}

#[async_trait]
impl RequestAuthenticator for FakeAuthenticator {
    async fn authenticate(&self, request: &AuthRequest) -> Result<RequestContext, AppError> {
        let token = request.bearer.as_deref().ok_or_else(unauthenticated)?;
        let mut ctx = lock(&self.contexts)
            .get(token)
            .cloned()
            .ok_or_else(unauthenticated)?;
        ctx.request_id.clone_from(&request.request_id);
        Ok(ctx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Arc;

    use rustdrive_domain::{Permission, Role, Scope, SubjectId};

    use crate::auth::Authenticator;
    use crate::ports::auth::Grants;

    fn identity(role_claims_present: bool) -> Identity {
        Identity {
            subject: SubjectId::new("alice"),
            primary_org: Some(OrgId::new("acme")),
            orgs: BTreeSet::from([OrgId::new("acme")]),
            org_grants: BTreeMap::from([(
                OrgId::new("acme"),
                Grants {
                    install: std::collections::BTreeSet::new(),
                    roles: BTreeSet::from([Role::Member]),
                    permissions: BTreeSet::from([Permission::AdminAudit]),
                },
            )]),
            global_grants: None,
            scopes: BTreeSet::from([Scope::Read]),
            role_claims_present,
        }
    }

    fn authenticator() -> (Authenticator, Arc<FakeAuthPort>) {
        let port = Arc::new(FakeAuthPort::default());
        let tenants = Arc::new(FakeTenantResolver::default());
        (Authenticator::new(port.clone(), tenants), port)
    }

    fn request(token: Option<&str>) -> AuthRequest {
        AuthRequest {
            bearer: token.map(str::to_owned),
            ..AuthRequest::default()
        }
    }

    #[tokio::test]
    async fn builds_the_context_with_role_table_and_claimed_permissions() {
        let (auth, port) = authenticator();
        port.insert("t", identity(true));
        let ctx = auth.authenticate(&request(Some("t"))).await.unwrap();
        assert_eq!(ctx.subject, SubjectId::new("alice"));
        assert!(
            ctx.has_permission(Permission::CreateSharedDrive),
            "from the role table"
        );
        assert!(
            ctx.has_permission(Permission::AdminAudit),
            "from org_permissions"
        );
        assert!(ctx.has_scope(Scope::Read));
    }

    #[tokio::test]
    async fn the_same_org_always_resolves_to_the_same_tenant() {
        let (auth, port) = authenticator();
        port.insert("t", identity(true));
        let a = auth.authenticate(&request(Some("t"))).await.unwrap();
        let b = auth.authenticate(&request(Some("t"))).await.unwrap();
        assert_eq!(a.tenant, b.tenant);
    }

    #[tokio::test]
    async fn missing_token_is_unauthenticated() {
        let (auth, _) = authenticator();
        let err = auth.authenticate(&request(None)).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unauthenticated);
        let err = auth
            .authenticate(&request(Some("bogus")))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unauthenticated);
    }

    #[tokio::test]
    async fn absent_role_claims_fail_closed_with_retry_after() {
        let (auth, port) = authenticator();
        port.insert("t", identity(false));
        let err = auth.authenticate(&request(Some("t"))).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::RoleClaimsMissing);
        assert!(err.retry_after().is_some());
    }
}
