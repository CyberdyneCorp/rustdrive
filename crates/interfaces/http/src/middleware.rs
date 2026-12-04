//! Middleware shared by every route: request IDs, header redaction, tracing.

use axum::Router;
use axum::extract::{MatchedPath, Request};
use axum::http::{HeaderName, HeaderValue, header};
use axum::middleware::{self, Next};
use axum::response::Response;
use rustdrive_api_types::headers;
use tower::ServiceBuilder;
use tower_http::request_id::{
    MakeRequestId, PropagateRequestIdLayer, RequestId, SetRequestIdLayer,
};
use tower_http::sensitive_headers::SetSensitiveRequestHeadersLayer;
use tower_http::trace::TraceLayer;

/// Header carrying the request ID on requests and responses.
pub const REQUEST_ID_HEADER: &str = "x-request-id";

const MAX_CLIENT_ID_LEN: usize = 64;

#[derive(Clone, Copy, Default)]
struct UuidRequestId;

impl MakeRequestId for UuidRequestId {
    fn make_request_id<B>(&mut self, _request: &axum::http::Request<B>) -> Option<RequestId> {
        let id = uuid::Uuid::new_v4().to_string();
        HeaderValue::from_str(&id).ok().map(RequestId::new)
    }
}

/// A client may supply its own request ID for correlation, but only a short, plain one, so it
/// cannot inject text into logs. Anything else is dropped and replaced by a generated ID.
fn is_acceptable_client_id(value: &HeaderValue) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_CLIENT_ID_LEN
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

async fn drop_unsafe_request_id(mut request: Request, next: Next) -> Response {
    let name = HeaderName::from_static(REQUEST_ID_HEADER);
    if request
        .headers()
        .get(&name)
        .is_some_and(|v| !is_acceptable_client_id(v))
    {
        request.headers_mut().remove(&name);
    }
    next.run(request).await
}

/// Path prefixes whose next segment is a credential (decision B8): link and file-request tokens.
const TOKEN_PATH_PREFIXES: [&str; 2] = ["/v1/s/", "/v1/r/"];

/// The path to log: the route template when a route matched (`/v1/s/{token}`), so no path
/// parameter is ever logged; otherwise the raw path with any public token segment redacted.
fn loggable_path<B>(request: &axum::http::Request<B>) -> String {
    if let Some(matched) = request.extensions().get::<MatchedPath>() {
        return matched.as_str().to_owned();
    }
    redact_token_segment(request.uri().path())
}

fn redact_token_segment(path: &str) -> String {
    for prefix in TOKEN_PATH_PREFIXES {
        if let Some(rest) = path.strip_prefix(prefix) {
            let tail = rest.find('/').map_or("", |i| &rest[i..]);
            return format!("{prefix}[redacted]{tail}");
        }
    }
    path.to_owned()
}

fn request_span(request: &axum::http::Request<axum::body::Body>) -> tracing::Span {
    let id = request
        .headers()
        .get(REQUEST_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    // Method and route only: no headers, no query string, no path parameters (they may carry
    // tokens).
    tracing::info_span!(
        "request",
        request_id = %id,
        method = %request.method(),
        path = %loggable_path(request),
    )
}

pub(crate) fn apply(router: Router) -> Router {
    let name = HeaderName::from_static(REQUEST_ID_HEADER);
    router.layer(
        ServiceBuilder::new()
            .layer(SetSensitiveRequestHeadersLayer::new([
                header::AUTHORIZATION,
                header::COOKIE,
                header::PROXY_AUTHORIZATION,
                HeaderName::from_static(headers::LINK_PASSWORD),
            ]))
            .layer(middleware::from_fn(drop_unsafe_request_id))
            .layer(SetRequestIdLayer::new(name.clone(), UuidRequestId))
            .layer(TraceLayer::new_for_http().make_span_with(request_span))
            .layer(PropagateRequestIdLayer::new(name)),
    )
}

#[cfg(test)]
mod tests {
    use super::{is_acceptable_client_id, redact_token_segment};
    use axum::http::HeaderValue;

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

    #[test]
    fn client_request_ids_are_restricted() {
        assert!(is_acceptable_client_id(&HeaderValue::from_static(
            "abc-123_x.y"
        )));
        assert!(!is_acceptable_client_id(&HeaderValue::from_static("")));
        assert!(!is_acceptable_client_id(&HeaderValue::from_static("a b")));
        assert!(!is_acceptable_client_id(&HeaderValue::from_static("x\"}{")));
        let long = "a".repeat(65);
        assert!(!is_acceptable_client_id(
            &HeaderValue::from_str(&long).unwrap()
        ));
    }
}
