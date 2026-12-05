//! Bearer authentication of `/mcp` (decision C3).
//!
//! The state's authenticator verifies the token (its `aud` must be `mcp.audience`, so an api
//! token is 401 here) and resolves the tenant, exactly as for REST. On success the request's
//! `RequestContext` is put in the request extensions, where rmcp hands it to the tools with the
//! rest of the HTTP request parts ([`principal`]). Failures never reach rmcp:
//!
//! - 401 with `WWW-Authenticate: Bearer resource_metadata="<document URL>"`, so an MCP client
//!   finds the authorization server (RFC 9728 section 5.1);
//! - 403 for a tenant the token does not name;
//! - 503 with `Retry-After` when the token's role claims are missing or a dependency is down:
//!   never an allow, never a denial.

use axum::Json;
use axum::extract::{Request, State};
use axum::http::header::{AUTHORIZATION, RETRY_AFTER, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use rmcp::model::ErrorCode as RpcErrorCode;
use rmcp::service::RequestContext as McpRequestContext;
use rmcp::{ErrorData, RoleServer};
use rustdrive_api_types::headers;
use rustdrive_application::auth::AuthRequest;
use rustdrive_application::{AppError, ErrorCode, RequestContext};
use serde_json::json;

use crate::McpState;
use crate::metadata_doc::metadata_url;

/// Authenticates the request, then passes it on with its `RequestContext`.
pub async fn authenticate(
    State(state): State<McpState>,
    mut request: Request,
    next: Next,
) -> Response {
    let auth_request = auth_request(request.headers());
    match state.auth.authenticate(&auth_request).await {
        Ok(ctx) => {
            request.extensions_mut().insert(ctx);
            next.run(request).await
        }
        Err(err) => {
            let token_sent = auth_request.bearer.is_some();
            rejection(&err, &metadata_url(&state.settings), token_sent)
        }
    }
}

/// The caller of a tool call or listing: the `RequestContext` [`authenticate`] attached.
pub fn principal(context: &McpRequestContext<RoleServer>) -> Result<&RequestContext, ErrorData> {
    context
        .extensions
        .get::<axum::http::request::Parts>()
        .and_then(|parts| parts.extensions.get::<RequestContext>())
        .ok_or_else(|| {
            // Only reachable if the router were mounted without `authenticate`.
            ErrorData::new(
                RpcErrorCode::INTERNAL_ERROR,
                "unauthenticated MCP request",
                None,
            )
        })
}

/// What the authenticator needs from the request headers.
fn auth_request(headers: &HeaderMap) -> AuthRequest {
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    AuthRequest {
        bearer: header(AUTHORIZATION.as_str()).and_then(|v| bearer_token(&v).map(str::to_owned)),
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

fn status_of(code: ErrorCode) -> StatusCode {
    match code {
        ErrorCode::Unauthenticated => StatusCode::UNAUTHORIZED,
        ErrorCode::Forbidden | ErrorCode::MissingOrg | ErrorCode::InsufficientScope => {
            StatusCode::FORBIDDEN
        }
        ErrorCode::RoleClaimsMissing | ErrorCode::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// The JSON answer to a failed authentication, with its challenge and retry headers.
fn rejection(err: &AppError, metadata_url: &str, token_sent: bool) -> Response {
    let status = status_of(err.code());
    let detail = (status != StatusCode::INTERNAL_SERVER_ERROR).then(|| err.detail().to_owned());
    tracing::debug!(code = %err.code(), "mcp request not authenticated");
    let body = json!({ "code": err.code().as_str(), "detail": detail });
    let mut response = (status, Json(body)).into_response();
    let headers = response.headers_mut();
    if status == StatusCode::UNAUTHORIZED
        && let Ok(value) = HeaderValue::from_str(&challenge(metadata_url, token_sent))
    {
        headers.insert(WWW_AUTHENTICATE, value);
    }
    if let Some(after) = err.retry_after() {
        headers.insert(RETRY_AFTER, HeaderValue::from(after.as_secs().max(1)));
    }
    response
}

/// `Bearer resource_metadata="…"`, plus `error="invalid_token"` when a token was refused
/// (RFC 6750 section 3.1).
fn challenge(metadata_url: &str, token_sent: bool) -> String {
    let error = if token_sent {
        ", error=\"invalid_token\""
    } else {
        ""
    };
    format!("Bearer resource_metadata=\"{metadata_url}\"{error}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn bearer_scheme_is_case_insensitive_and_needs_a_token() {
        assert_eq!(bearer_token("Bearer abc"), Some("abc"));
        assert_eq!(bearer_token("bearer  abc "), Some("abc"));
        assert_eq!(bearer_token("Basic abc"), None);
        assert_eq!(bearer_token("Bearer "), None);
    }

    #[test]
    fn a_missing_token_gets_the_metadata_challenge() {
        let err = AppError::new(ErrorCode::Unauthenticated, "a bearer token is required");
        let response = rejection(
            &err,
            "https://d/.well-known/oauth-protected-resource/mcp",
            false,
        );
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response.headers()[WWW_AUTHENTICATE],
            "Bearer resource_metadata=\"https://d/.well-known/oauth-protected-resource/mcp\""
        );
    }

    #[test]
    fn a_refused_token_is_named_invalid() {
        let err = AppError::new(ErrorCode::Unauthenticated, "wrong audience");
        let response = rejection(&err, "https://d/m", true);
        let value = response.headers()[WWW_AUTHENTICATE]
            .to_str()
            .unwrap_or_default();
        assert!(value.ends_with("error=\"invalid_token\""), "{value}");
    }

    #[test]
    fn missing_role_claims_and_outages_are_503_never_a_denial() {
        let err = AppError::new(ErrorCode::RoleClaimsMissing, "refresh")
            .with_retry_after(Duration::from_secs(1));
        let response = rejection(&err, "u", true);
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[RETRY_AFTER], "1");
        assert!(!response.headers().contains_key(WWW_AUTHENTICATE));
        let err = AppError::unavailable("graph down");
        assert_eq!(
            rejection(&err, "u", true).status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[test]
    fn a_foreign_tenant_is_403_and_internal_detail_stays_in_the_log() {
        let err = AppError::forbidden("not one of the token's organizations");
        assert_eq!(rejection(&err, "u", true).status(), StatusCode::FORBIDDEN);
        let err = AppError::internal("secret detail");
        assert_eq!(
            rejection(&err, "u", true).status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }
}
