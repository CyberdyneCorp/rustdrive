//! The headers of every sites response (task 5.3, decision C16).
//!
//! Applied as the outermost layer, so they hold for site files, listings, redirects, errors
//! and the health routes alike: any `Set-Cookie` is removed (a site never sets one), and
//! `X-Content-Type-Options`, `Referrer-Policy` and `Cross-Origin-Resource-Policy` are fixed.
//! A response that carries no `Content-Security-Policy` (a 404, the apex page) gets
//! `sites.default_csp`; a site's own policy is set by the handler.

use axum::extract::{Request, State};
use axum::http::header::{
    CONTENT_SECURITY_POLICY, REFERRER_POLICY, SET_COOKIE, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderName, HeaderValue};
use axum::middleware::Next;
use axum::response::Response;

pub const CROSS_ORIGIN_RESOURCE_POLICY: HeaderName =
    HeaderName::from_static("cross-origin-resource-policy");

/// The middleware: `default_csp` is `sites.default_csp`.
pub async fn secure(
    State(default_csp): State<HeaderValue>,
    request: Request,
    next: Next,
) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.remove(SET_COOKIE);
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    headers.insert(
        CROSS_ORIGIN_RESOURCE_POLICY,
        HeaderValue::from_static("same-site"),
    );
    headers
        .entry(CONTENT_SECURITY_POLICY)
        .or_insert(default_csp);
    response
}
