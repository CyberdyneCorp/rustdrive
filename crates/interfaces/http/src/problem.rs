//! RFC 9457 problem+json responses with a stable `code` ([`rustdrive_api_types::Problem`]).

use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use rustdrive_api_types::{ErrorCode, Problem, SchemaViolation};
use rustdrive_application::ProblemExtra;

pub(crate) const CONTENT_TYPE: &str = "application/problem+json";

/// A problem+json response; `title` is the status's reason phrase.
pub(crate) fn problem_response(
    status: StatusCode,
    code: ErrorCode,
    detail: Option<String>,
) -> Response {
    problem_with(status, code, detail, None)
}

/// [`problem_response`] with the code's extra member (`offset`, `violations`, `users`,
/// `reason` or `mismatch`).
pub(crate) fn problem_with(
    status: StatusCode,
    code: ErrorCode,
    detail: Option<String>,
    extra: Option<&ProblemExtra>,
) -> Response {
    let mut problem = Problem {
        kind: "about:blank".into(),
        title: status.canonical_reason().unwrap_or("Error").into(),
        status: status.as_u16(),
        code,
        detail,
        instance: None,
        offset: None,
        violations: None,
        users: None,
        reason: None,
        mismatch: None,
        balance: None,
        required: None,
    };
    match extra {
        Some(ProblemExtra::Offset(at)) => problem.offset = u64::try_from(*at).ok(),
        Some(ProblemExtra::Violations(found)) => {
            let wire = found.iter().map(|v| SchemaViolation {
                pointer: v.pointer.clone(),
                message: v.message.clone(),
            });
            problem.violations = Some(wire.collect());
        }
        Some(ProblemExtra::Users(users)) => {
            problem.users = Some(users.iter().map(|u| u.as_str().to_owned()).collect());
        }
        Some(ProblemExtra::Reason(reason)) => problem.reason = Some(reason.clone()),
        Some(ProblemExtra::Mismatch(mismatch)) => problem.mismatch = Some(mismatch.clone()),
        Some(ProblemExtra::Credits { balance, required }) => {
            problem.balance = Some(balance.to_string());
            problem.required = Some(required.to_string());
        }
        // The figures reach the wire with quotas task 4.2.
        Some(ProblemExtra::Quota(_)) | None => {}
    }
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
