//! Extractors that authenticate the caller.
//!
//! [`Authenticated`] hands the bearer token, the tenant header and the request ID to the
//! state's `RequestAuthenticator`. [`RequireScope`] then routes the caller (phase 8, T4): it
//! carries the services of the shard holding the caller's tenant, the only services a route
//! can reach. Routes declare the scope they need with a typed parameter,
//! `RequireScope<Write>`, so the scope rule lives in the handler signature and the OpenAPI
//! `security` entry next to it. A route that also needs a product permission names it as the
//! second parameter, `RequireScope<Admin, AdminAudit>` (see [`super::permissions`]).

use std::marker::PhantomData;

use axum::extract::FromRequestParts;
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use rustdrive_api_types::headers;
use rustdrive_application::RequestContext;
use rustdrive_application::auth::AuthRequest;
use rustdrive_application::auth::permissions::authorize_permission;
use rustdrive_application::tenancy::TenantServices;
use rustdrive_domain::Scope;

use super::permissions::{NoPermission, PermissionMarker};
use crate::error::ApiError;
use crate::state::AppState;

/// The authenticated caller, without a scope requirement.
#[derive(Debug, Clone)]
pub struct Authenticated(pub RequestContext);

impl FromRequestParts<AppState> for Authenticated {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let request = auth_request(parts);
        let ctx = state.auth.authenticate(&request).await?;
        crate::trace::record_tenant(ctx.tenant);
        Ok(Self(ctx))
    }
}

/// What the authenticator needs from the request headers.
fn auth_request(parts: &Parts) -> AuthRequest {
    let header = |name: &str| {
        parts
            .headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    AuthRequest {
        bearer: parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(bearer_token)
            .map(str::to_owned),
        tenant: header(headers::TENANT),
        request_id: header(headers::REQUEST_ID),
    }
}

/// The token of an `Authorization: Bearer <token>` header (scheme is case-insensitive).
fn bearer_token(value: &str) -> Option<&str> {
    let (scheme, token) = value.split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
}

/// A scope a route requires; implemented by [`Read`], [`Write`] and [`Admin`].
pub trait ScopeMarker: Send + Sync + 'static {
    const SCOPE: Scope;
}

/// `rustdrive:read`.
#[derive(Debug, Clone, Copy)]
pub struct Read;
/// `rustdrive:write`.
#[derive(Debug, Clone, Copy)]
pub struct Write;
/// `rustdrive:admin`.
#[derive(Debug, Clone, Copy)]
pub struct Admin;

impl ScopeMarker for Read {
    const SCOPE: Scope = Scope::Read;
}

impl ScopeMarker for Write {
    const SCOPE: Scope = Scope::Write;
}

impl ScopeMarker for Admin {
    const SCOPE: Scope = Scope::Admin;
}

/// The authenticated caller, whose token carries scope `S` (403 `insufficient_scope`
/// otherwise) and who holds permission `P` (403 `forbidden` otherwise, recorded as an
/// `authz.denied` audit event), with the services of the shard holding its tenant (503
/// `shard_unavailable` when that shard cannot be reached).
#[derive(Debug, Clone)]
pub struct RequireScope<S: ScopeMarker, P: PermissionMarker = NoPermission> {
    pub ctx: RequestContext,
    pub services: TenantServices,
    marker: PhantomData<(S, P)>,
}

impl<S: ScopeMarker, P: PermissionMarker> FromRequestParts<AppState> for RequireScope<S, P> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let Authenticated(ctx) = Authenticated::from_request_parts(parts, state).await?;
        ctx.require_scope(S::SCOPE)?;
        let services = state.services_for(&ctx).await?;
        if let Some(permission) = P::PERMISSION {
            authorize_permission(&services, &ctx, permission).await?;
        }
        Ok(Self {
            ctx,
            services,
            marker: PhantomData,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Request;

    #[test]
    fn bearer_scheme_is_case_insensitive_and_needs_a_token() {
        assert_eq!(bearer_token("Bearer abc"), Some("abc"));
        assert_eq!(bearer_token("bearer  abc "), Some("abc"));
        assert_eq!(bearer_token("Basic abc"), None);
        assert_eq!(bearer_token("Bearer "), None);
        assert_eq!(bearer_token("Bearer"), None);
    }

    #[test]
    fn auth_request_reads_token_tenant_and_request_id() {
        let (parts, ()) = Request::builder()
            .header("authorization", "Bearer t1")
            .header(headers::TENANT, "org-b")
            .header(headers::REQUEST_ID, "r-1")
            .body(())
            .unwrap()
            .into_parts();
        let req = auth_request(&parts);
        assert_eq!(req.bearer.as_deref(), Some("t1"));
        assert_eq!(req.tenant.as_deref(), Some("org-b"));
        assert_eq!(req.request_id.as_deref(), Some("r-1"));
    }
}
