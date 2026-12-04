//! RFC 9457 problem+json responses with a stable `code` ([`rustdrive_api_types::Problem`]).

use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use rustdrive_api_types::{ErrorCode, Problem};

pub(crate) const CONTENT_TYPE: &str = "application/problem+json";

/// A problem+json response; `title` is the status's reason phrase.
pub(crate) fn problem_response(
    status: StatusCode,
    code: ErrorCode,
    detail: Option<String>,
) -> Response {
    let problem = Problem {
        kind: "about:blank".into(),
        title: status.canonical_reason().unwrap_or("Error").into(),
        status: status.as_u16(),
        code,
        detail,
        instance: None,
    };
    let body = serde_json::to_vec(&problem).unwrap_or_default();
    (status, [(header::CONTENT_TYPE, CONTENT_TYPE)], body).into_response()
}

/// Fallback for unknown routes.
pub(crate) async fn not_found() -> Response {
    problem_response(StatusCode::NOT_FOUND, ErrorCode::NotFound, None)
}

/// Fallback for a known route called with another method.
pub(crate) async fn method_not_allowed() -> Response {
    problem_response(
        StatusCode::METHOD_NOT_ALLOWED,
        ErrorCode::InvalidRequest,
        Some("method not allowed on this resource".into()),
    )
}
