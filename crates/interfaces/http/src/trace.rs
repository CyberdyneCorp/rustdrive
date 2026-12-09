//! The request span of every api route (phase 7, decision S13).
//!
//! - The span carries the request ID, the method and the route template, never a header, the
//!   query string or a path parameter (they may hold tokens). `tenant_id` is recorded once the
//!   caller is authenticated, the status once the response is ready.
//! - A `traceparent` header is believed only from a peer in `api.trusted_proxies`
//!   ([`FromTrustedProxy`], set by [`crate::client_ip::layer`]); any other request starts a new
//!   trace, so a client cannot join or forge the server's traces.
//! - The probes (`/healthz`, `/readyz`) get a `trace`-level span: it shows in `trace` logs for
//!   correlation, but the exporter, which takes `info` and above, never sees it. `/metrics` has
//!   its own listener without this middleware.

use std::time::Duration;

use axum::body::Body;
use axum::extract::MatchedPath;
use axum::http::{Request, Response};
use rustdrive_application::trace_context;
use tracing::Span;
use tracing::field::Empty;

use crate::client_ip::FromTrustedProxy;
use crate::middleware::REQUEST_ID_HEADER;

/// The W3C trace context header.
pub const TRACEPARENT_HEADER: &str = "traceparent";

/// Path prefixes whose next segment is a credential (decision B8): link and file-request tokens.
const TOKEN_PATH_PREFIXES: [&str; 2] = ["/v1/s/", "/v1/r/"];

const PROBES: [&str; 2] = ["/healthz", "/readyz"];

/// The path to record: the route template when a route matched (`/v1/s/{token}`), so no path
/// parameter is ever recorded; otherwise the raw path with any public token segment redacted.
fn loggable_path<B>(request: &Request<B>) -> String {
    if let Some(matched) = request.extensions().get::<MatchedPath>() {
        return matched.as_str().to_owned();
    }
    redact_token_segment(request.uri().path())
}

pub(crate) fn redact_token_segment(path: &str) -> String {
    for prefix in TOKEN_PATH_PREFIXES {
        if let Some(rest) = path.strip_prefix(prefix) {
            let tail = rest.find('/').map_or("", |i| &rest[i..]);
            return format!("{prefix}[redacted]{tail}");
        }
    }
    path.to_owned()
}

fn header<'a, B>(request: &'a Request<B>, name: &str) -> Option<&'a str> {
    request.headers().get(name).and_then(|v| v.to_str().ok())
}

/// The caller's `traceparent`, when the request came through a trusted proxy.
fn trusted_traceparent<B>(request: &Request<B>) -> Option<&str> {
    request
        .extensions()
        .get::<FromTrustedProxy>()
        .and_then(|_| header(request, TRACEPARENT_HEADER))
}

/// `TraceLayer`'s span for `request`.
pub(crate) fn request_span(request: &Request<Body>) -> Span {
    let id = header(request, REQUEST_ID_HEADER).unwrap_or("");
    let path = loggable_path(request);
    if PROBES.contains(&request.uri().path()) {
        return tracing::trace_span!("request", request_id = %id, path = %path);
    }
    let method = request.method();
    let span = tracing::info_span!(
        "request",
        otel.name = %format!("{method} {path}"),
        otel.kind = "server",
        otel.status_code = Empty,
        request_id = %id,
        method = %method,
        path = %path,
        tenant_id = Empty,
        status = Empty,
    );
    trace_context::set_parent(&span, trusted_traceparent(request));
    span
}

/// `TraceLayer`'s response callback: records the status (a 5xx marks the span as an error).
pub(crate) fn record_response(response: &Response<Body>, latency: Duration, span: &Span) {
    let status = response.status();
    span.record("status", status.as_u16());
    if status.is_server_error() {
        span.record("otel.status_code", "ERROR");
    }
    tracing::debug!(
        status = status.as_u16(),
        latency_ms = latency.as_millis(),
        "response"
    );
}

/// Records the authenticated tenant on the current request span.
pub(crate) fn record_tenant(tenant: impl std::fmt::Display) {
    Span::current().record("tenant_id", tracing::field::display(tenant));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unmatched_public_token_paths_are_redacted() {
        assert_eq!(redact_token_segment("/v1/s/abc"), "/v1/s/[redacted]");
        assert_eq!(
            redact_token_segment("/v1/s/abc/content/x"),
            "/v1/s/[redacted]/content/x"
        );
        assert_eq!(
            redact_token_segment("/v1/r/abc/uploads"),
            "/v1/r/[redacted]/uploads"
        );
        assert_eq!(redact_token_segment("/v1/files/abc"), "/v1/files/abc");
    }

    fn with_traceparent(trusted: bool) -> Request<Body> {
        let mut request = Request::get("/v1/me")
            .header(
                TRACEPARENT_HEADER,
                "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
            )
            .body(Body::empty())
            .unwrap();
        if trusted {
            request.extensions_mut().insert(FromTrustedProxy);
        }
        request
    }

    #[test]
    fn only_a_trusted_proxy_passes_a_traceparent() {
        assert!(trusted_traceparent(&with_traceparent(true)).is_some());
        assert!(trusted_traceparent(&with_traceparent(false)).is_none());
    }
}
