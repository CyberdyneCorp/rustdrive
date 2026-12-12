//! [`RequireOperator`]: the only way into `/v1/operator/*` (tui-console K11).
//!
//! The caller must carry the `rustdrive:admin` scope (403 `insufficient_scope`) and hold
//! `drive.operator.read` in the operator organization (403 `forbidden`, recorded as an
//! `authz.denied` event in the caller's tenant). An undecided caller (role claims missing, the
//! identity provider, the catalog, the request limiter or the denial's audit append
//! unreachable) is 503 with `Retry-After`, never 200 or 403.
//! The per-subject request limit is taken last (429 `rate_limited`).
//!
//! The operator services reach a handler only as a request extension that the runtime layers
//! on the operator routes alone, and only when `operator.enabled`: a tenant route cannot name
//! them, and without them the operator routes are not mounted (404).

use std::sync::{Arc, OnceLock};

use axum::extract::{FromRequestParts, MatchedPath, Request};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::middleware::Next;
use axum::response::Response;
use rustdrive_application::auth::permissions::authorize_install_permission;
use rustdrive_application::metrics::record_operator_request;
use rustdrive_application::operator::{OperatorContext, OperatorServices, undetermined};
use rustdrive_application::{AppError, RequestContext};
use rustdrive_domain::{InstallPermission, Scope, TenantId};

use super::Authenticated;
use crate::error::ApiError;
use crate::state::AppState;

/// An authorized operator, with the operator services.
#[derive(Debug, Clone)]
pub struct RequireOperator {
    pub op: OperatorContext,
    /// The caller's tenant: page tokens are bound to it.
    pub tenant: TenantId,
    pub services: Arc<OperatorServices>,
}

/// Who called, filled by the extractor for the log line of [`observe`].
#[derive(Debug, Clone, Default)]
struct Caller(Arc<OnceLock<String>>);

impl FromRequestParts<AppState> for RequireOperator {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let services = parts
            .extensions
            .get::<Arc<OperatorServices>>()
            .cloned()
            .ok_or_else(AppError::not_found)?;
        let Authenticated(ctx) = Authenticated::from_request_parts(parts, state).await?;
        if let Some(caller) = parts.extensions.get::<Caller>() {
            let _ = caller.0.set(ctx.subject.as_str().to_owned());
        }
        authorize(state, &ctx).await.map_err(undetermined)?;
        let op = OperatorContext::authorize(&ctx)?;
        services.admit(&op).await?;
        Ok(Self {
            op,
            tenant: ctx.tenant,
            services,
        })
    }
}

/// The scope first, then the install permission; a missing permission is recorded in the
/// caller's tenant before the 403.
async fn authorize(state: &AppState, ctx: &RequestContext) -> Result<(), AppError> {
    ctx.require_scope(Scope::Admin)?;
    let needed = InstallPermission::OperatorRead;
    if ctx.has_install_permission(needed) {
        return Ok(());
    }
    let services = state.services_for(ctx).await?;
    authorize_install_permission(&services, ctx, needed).await
}

/// Middleware of the operator routes: logs each read at info level (subject, route, status)
/// and counts it in `rustdrive_operator_requests_total{endpoint, outcome}`.
pub async fn observe(mut request: Request, next: Next) -> Response {
    let caller = Caller::default();
    request.extensions_mut().insert(caller.clone());
    let endpoint = request
        .extensions()
        .get::<MatchedPath>()
        .map_or("unknown", |p| endpoint_label(p.as_str()));
    let response = next.run(request).await;
    let status = response.status();
    let outcome = outcome(status);
    record_operator_request(endpoint, outcome);
    tracing::info!(
        subject = caller.0.get().map_or("-", String::as_str),
        endpoint,
        status = status.as_u16(),
        outcome,
        "operator read"
    );
    response
}

/// The route templates of the operator API, as metric labels (a fixed set).
const ENDPOINTS: [&str; 8] = [
    "/v1/operator/overview",
    "/v1/operator/shards",
    "/v1/operator/tenants",
    "/v1/operator/tenants/{orgId}",
    "/v1/operator/moves",
    "/v1/operator/moves/{moveId}",
    "/v1/operator/usage",
    "/v1/operator/jobs",
];

fn endpoint_label(template: &str) -> &'static str {
    ENDPOINTS
        .into_iter()
        .find(|e| *e == template)
        .unwrap_or("unknown")
}

fn outcome(status: StatusCode) -> &'static str {
    match status.as_u16() {
        200..=299 => "ok",
        401 => "unauthenticated",
        403 => "denied",
        429 => "rate_limited",
        503 => "unavailable",
        _ => "error",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcomes_follow_the_status() {
        let pairs = [
            (200, "ok"),
            (401, "unauthenticated"),
            (403, "denied"),
            (404, "error"),
            (429, "rate_limited"),
            (503, "unavailable"),
        ];
        for (code, want) in pairs {
            assert_eq!(outcome(StatusCode::from_u16(code).unwrap()), want);
            assert!(rustdrive_application::metrics::OPERATOR_OUTCOMES.contains(&want));
        }
    }

    #[test]
    fn only_operator_templates_become_labels() {
        assert_eq!(
            endpoint_label("/v1/operator/moves/{moveId}"),
            "/v1/operator/moves/{moveId}"
        );
        assert_eq!(endpoint_label("/v1/operator/moves/123"), "unknown");
    }
}
