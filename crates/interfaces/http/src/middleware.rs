//! Middleware shared by every route: request IDs, header redaction, tracing ([`crate::trace`]).

use axum::Router;
use axum::extract::Request;
use axum::http::{HeaderName, HeaderValue, header};
use axum::middleware::{self, Next};
use axum::response::Response;
use rustdrive_api_types::headers;
use tower::ServiceBuilder;
use tower_http::request_id::{
    MakeRequestId, PropagateRequestIdLayer, RequestId, SetRequestIdLayer,
};
use tower_http::sensitive_headers::SetSensitiveRequestHeadersLayer;
use tower_http::trace::{DefaultOnFailure, TraceLayer};
use tracing::Level;

use crate::trace;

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
            .layer(
                TraceLayer::new_for_http()
                    .make_span_with(trace::request_span)
                    .on_response(trace::record_response)
                    // `error.rs` logs a failed request at `error`, once, with its cause; the
                    // classifier's line stays a warning so a 500 is reported once.
                    .on_failure(DefaultOnFailure::new().level(Level::WARN)),
            )
            .layer(PropagateRequestIdLayer::new(name)),
    )
}

#[cfg(test)]
mod tests {
    use super::is_acceptable_client_id;
    use axum::http::HeaderValue;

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
