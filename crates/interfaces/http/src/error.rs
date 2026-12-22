//! The single `ApiError` → problem+json mapper (streams.md section 1).
//!
//! Every handler returns [`ApiResult`]; extractor rejections are converted here too, so every
//! error body is `application/problem+json` with a stable `code`.

use std::borrow::Cow;

use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use rustdrive_api_types::ErrorCode as WireCode;
use rustdrive_application::{AppError, ErrorCode};

use crate::problem::problem_with;

pub type ApiResult<T> = Result<T, ApiError>;

/// A failed request.
#[derive(Debug)]
pub struct ApiError(pub AppError);

impl ApiError {
    pub fn new(code: ErrorCode, detail: impl Into<Cow<'static, str>>) -> Self {
        Self(AppError::new(code, detail))
    }

    pub fn code(&self) -> ErrorCode {
        self.0.code()
    }
}

impl From<AppError> for ApiError {
    fn from(err: AppError) -> Self {
        Self(err)
    }
}

impl From<JsonRejection> for ApiError {
    fn from(rejection: JsonRejection) -> Self {
        let code = match rejection {
            JsonRejection::MissingJsonContentType(_) => ErrorCode::UnsupportedMediaType,
            _ if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE => ErrorCode::PayloadTooLarge,
            _ => ErrorCode::InvalidRequest,
        };
        Self::new(code, rejection.body_text())
    }
}

impl From<QueryRejection> for ApiError {
    fn from(rejection: QueryRejection) -> Self {
        Self::new(ErrorCode::InvalidRequest, rejection.body_text())
    }
}

impl From<PathRejection> for ApiError {
    fn from(rejection: PathRejection) -> Self {
        Self::new(ErrorCode::InvalidRequest, rejection.body_text())
    }
}

/// HTTP status and wire code of an application error code.
pub(crate) fn status_of(code: ErrorCode) -> (StatusCode, WireCode) {
    use ErrorCode as C;
    match code {
        C::InvalidRequest => (StatusCode::BAD_REQUEST, WireCode::InvalidRequest),
        C::Unauthenticated => (StatusCode::UNAUTHORIZED, WireCode::Unauthenticated),
        C::InsufficientScope => (StatusCode::FORBIDDEN, WireCode::InsufficientScope),
        C::Forbidden => (StatusCode::FORBIDDEN, WireCode::Forbidden),
        C::MissingOrg => (StatusCode::FORBIDDEN, WireCode::MissingOrg),
        // A quarantined node does not exist for the caller (decision B9): internal only.
        C::NotFound | C::Quarantined => (StatusCode::NOT_FOUND, WireCode::NotFound),
        C::NameConflict => (StatusCode::CONFLICT, WireCode::NameConflict),
        C::Cycle => (StatusCode::CONFLICT, WireCode::Cycle),
        C::OffsetMismatch => (StatusCode::CONFLICT, WireCode::OffsetMismatch),
        C::Conflict => (StatusCode::CONFLICT, WireCode::Conflict),
        C::ContentDestroyed => (StatusCode::GONE, WireCode::ContentDestroyed),
        C::CursorExpired => (StatusCode::GONE, WireCode::CursorExpired),
        C::PreconditionFailed => (
            StatusCode::PRECONDITION_FAILED,
            WireCode::PreconditionFailed,
        ),
        C::PayloadTooLarge => (StatusCode::PAYLOAD_TOO_LARGE, WireCode::PayloadTooLarge),
        C::UnsupportedMediaType => (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            WireCode::UnsupportedMediaType,
        ),
        C::RangeNotSatisfiable => (
            StatusCode::RANGE_NOT_SATISFIABLE,
            WireCode::RangeNotSatisfiable,
        ),
        C::DepthLimit => (StatusCode::UNPROCESSABLE_ENTITY, WireCode::DepthLimit),
        C::IdempotencyMismatch => (
            StatusCode::UNPROCESSABLE_ENTITY,
            WireCode::IdempotencyMismatch,
        ),
        C::Internal => (StatusCode::INTERNAL_SERVER_ERROR, WireCode::Internal),
        C::Integrity => (StatusCode::INTERNAL_SERVER_ERROR, WireCode::Integrity),
        C::NotImplemented => (StatusCode::NOT_IMPLEMENTED, WireCode::NotImplemented),
        C::RoleClaimsMissing => (StatusCode::SERVICE_UNAVAILABLE, WireCode::RoleClaimsMissing),
        C::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, WireCode::Unavailable),
        C::LastOwner => (StatusCode::CONFLICT, WireCode::LastOwner),
        C::InvalidRoleForSubject => (
            StatusCode::UNPROCESSABLE_ENTITY,
            WireCode::InvalidRoleForSubject,
        ),
        C::InvalidSubject => (StatusCode::UNPROCESSABLE_ENTITY, WireCode::InvalidSubject),
        C::LinkGone => (StatusCode::GONE, WireCode::LinkGone),
        C::RateLimited => (StatusCode::TOO_MANY_REQUESTS, WireCode::RateLimited),
        C::PasswordRequired => (StatusCode::UNAUTHORIZED, WireCode::PasswordRequired),
        C::InvalidQuery => (StatusCode::BAD_REQUEST, WireCode::InvalidQuery),
        C::SchemaViolation => (StatusCode::UNPROCESSABLE_ENTITY, WireCode::SchemaViolation),
        C::InvalidAnchor => (StatusCode::UNPROCESSABLE_ENTITY, WireCode::InvalidAnchor),
        C::InvalidMention => (StatusCode::UNPROCESSABLE_ENTITY, WireCode::InvalidMention),
        C::Locked => (StatusCode::LOCKED, WireCode::Locked),
        C::HookRejected => (StatusCode::UNPROCESSABLE_ENTITY, WireCode::HookRejected),
        C::EgressBlocked => (StatusCode::UNPROCESSABLE_ENTITY, WireCode::EgressBlocked),
        C::InvalidComponent => (StatusCode::UNPROCESSABLE_ENTITY, WireCode::InvalidComponent),
        C::InsufficientCredits => (StatusCode::PAYMENT_REQUIRED, WireCode::InsufficientCredits),
        C::QuotaExceeded => (StatusCode::INSUFFICIENT_STORAGE, WireCode::QuotaExceeded),
        C::ConfirmationInvalid => (StatusCode::CONFLICT, WireCode::ConfirmationInvalid),
        C::SlugTaken => (StatusCode::CONFLICT, WireCode::SlugTaken),
        C::Retained => (StatusCode::CONFLICT, WireCode::Retained),
        C::NoThumbnail => (StatusCode::NOT_FOUND, WireCode::NoThumbnail),
        C::AiOff => (StatusCode::NOT_FOUND, WireCode::AiOff),
        C::NoInsights => (StatusCode::NOT_FOUND, WireCode::NoInsights),
        C::AiNotAllowed => (StatusCode::CONFLICT, WireCode::AiNotAllowed),
        C::AiLimit => (StatusCode::TOO_MANY_REQUESTS, WireCode::AiLimit),
        C::TenantMoving => (StatusCode::SERVICE_UNAVAILABLE, WireCode::TenantMoving),
        // A refused transaction the router could not retry elsewhere (phase 8 T5): internal.
        C::ShardUnavailable | C::TenantNotHere => {
            (StatusCode::SERVICE_UNAVAILABLE, WireCode::ShardUnavailable)
        }
    }
}

/// `WWW-Authenticate` for authentication and scope failures (RFC 6750).
fn challenge(code: ErrorCode) -> Option<HeaderValue> {
    match code {
        ErrorCode::Unauthenticated => Some(HeaderValue::from_static("Bearer realm=\"rustdrive\"")),
        ErrorCode::InsufficientScope => Some(HeaderValue::from_static(
            "Bearer realm=\"rustdrive\", error=\"insufficient_scope\"",
        )),
        _ => None,
    }
}

/// Whether the failure is the server's (logged as an error with its source). A storage quota
/// refusal is the caller's, whatever its 507 says: a full organization would otherwise log an
/// error for each upload it tries.
fn is_failure(err: &AppError, status: StatusCode) -> bool {
    let refused = matches!(
        err.code(),
        ErrorCode::NotImplemented | ErrorCode::QuotaExceeded
    );
    status.is_server_error() && !refused
}

// One `tracing` macro per function: clippy counts each expansion's branches.
fn log(err: &AppError, status: StatusCode) {
    if is_failure(err, status) {
        log_failure(err);
    } else {
        log_rejection(err);
    }
}

fn log_failure(err: &AppError) {
    tracing::error!(code = %err.code(), error = ?err, "request failed");
}

fn log_rejection(err: &AppError) {
    tracing::debug!(code = %err.code(), detail = err.detail(), "request rejected");
}

/// The detail the client may see: an internal error's text stays in the log.
fn client_detail(err: &AppError) -> Option<String> {
    (err.code() != ErrorCode::Internal).then(|| err.detail().to_owned())
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let err = self.0;
        let (status, code) = status_of(err.code());
        log(&err, status);
        rustdrive_application::quota::metrics::count_refusal("api", &err);
        let detail = client_detail(&err);
        let mut response = problem_with(status, code, detail, err.extra());
        let headers = response.headers_mut();
        if let Some(after) = err.retry_after() {
            headers.insert(
                header::RETRY_AFTER,
                HeaderValue::from(after.as_secs().max(1)),
            );
        }
        if let Some(value) = challenge(err.code()) {
            headers.insert(header::WWW_AUTHENTICATE, value);
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn every_code_has_its_own_wire_name() {
        for code in ErrorCode::ALL {
            if matches!(code, ErrorCode::Quarantined | ErrorCode::TenantNotHere) {
                continue;
            }
            let (_, wire) = status_of(code);
            let wire = serde_json::to_value(wire).unwrap();
            assert_eq!(wire, code.as_str(), "{code:?}");
        }
    }

    #[test]
    fn a_quota_refusal_is_counted_once_on_the_api() {
        let refusal = rustdrive_domain::Refusal {
            scope: rustdrive_domain::QuotaScope::Tenant,
            limit_bytes: 10,
            used_bytes: 10,
            required_bytes: 1,
        };
        let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
        metrics::with_local_recorder(&recorder, || {
            let res = ApiError(AppError::quota_exceeded(refusal)).into_response();
            assert_eq!(res.status(), StatusCode::INSUFFICIENT_STORAGE);
            let other = ApiError(AppError::not_found()).into_response();
            assert_eq!(other.status(), StatusCode::NOT_FOUND);
        });
        let rendered = recorder.handle().render();
        let counted: Vec<&str> = rendered
            .lines()
            .filter(|l| l.starts_with("rustdrive_quota_refusals_total"))
            .collect();
        assert_eq!(
            counted,
            ["rustdrive_quota_refusals_total{interface=\"api\",scope=\"tenant\"} 1"]
        );
    }

    #[test]
    fn a_quota_refusal_is_not_logged_as_a_server_failure() {
        let full = StatusCode::INSUFFICIENT_STORAGE;
        assert!(!is_failure(&AppError::quota_exceeded_anonymous(), full));
        let down = StatusCode::SERVICE_UNAVAILABLE;
        assert!(is_failure(&AppError::unavailable("down"), down));
    }

    #[test]
    fn quarantine_is_never_sent() {
        assert_eq!(
            status_of(ErrorCode::Quarantined),
            (StatusCode::NOT_FOUND, WireCode::NotFound)
        );
    }

    #[test]
    fn phase_two_codes_have_their_statuses() {
        let cases = [
            (ErrorCode::Unavailable, 503),
            (ErrorCode::LastOwner, 409),
            (ErrorCode::InvalidRoleForSubject, 422),
            (ErrorCode::InvalidSubject, 422),
            (ErrorCode::LinkGone, 410),
            (ErrorCode::RateLimited, 429),
            (ErrorCode::PasswordRequired, 401),
            (ErrorCode::Locked, 423),
        ];
        for (code, status) in cases {
            assert_eq!(status_of(code).0.as_u16(), status, "{code:?}");
        }
        let res = ApiError(AppError::rate_limited(Duration::from_secs(12))).into_response();
        assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(res.headers()[header::RETRY_AFTER], "12");
        let res = ApiError::new(ErrorCode::PasswordRequired, "password").into_response();
        assert!(
            !res.headers().contains_key(header::WWW_AUTHENTICATE),
            "a link password is not a bearer challenge"
        );
    }

    /// Retention R6: not 423 (a lock another user releases), not 403 (the caller has access).
    #[test]
    fn retained_content_is_a_conflict_that_names_no_hold() {
        let retained = (StatusCode::CONFLICT, WireCode::Retained);
        assert_eq!(status_of(ErrorCode::Retained), retained);
        assert!(!is_failure(&AppError::retained(), StatusCode::CONFLICT));
    }

    /// Thumbnails TH9: a readable file without a thumbnail is a 404 of its own, not a failure.
    #[test]
    fn a_missing_thumbnail_is_a_404_with_its_own_code() {
        let none = (StatusCode::NOT_FOUND, WireCode::NoThumbnail);
        assert_eq!(status_of(ErrorCode::NoThumbnail), none);
        assert!(!is_failure(
            &AppError::no_thumbnail(),
            StatusCode::NOT_FOUND
        ));
    }

    /// AI pipeline AI2, AI3, AI15 and AI18: refusals of the caller, not failures.
    #[test]
    fn ai_refusals_have_their_own_codes() {
        let cases = [
            (AppError::ai_off(), 404, WireCode::AiOff),
            (AppError::no_insights(), 404, WireCode::NoInsights),
            (AppError::ai_not_allowed(), 409, WireCode::AiNotAllowed),
            (
                AppError::ai_limit(std::time::Duration::from_secs(60)),
                429,
                WireCode::AiLimit,
            ),
        ];
        for (error, expected, wire) in cases {
            let (status, code) = status_of(error.code());
            assert_eq!((status.as_u16(), code), (expected, wire));
            assert!(!is_failure(&error, status), "{expected}");
        }
    }

    #[test]
    fn statuses_follow_the_api_conventions() {
        let cases = [
            (ErrorCode::NotFound, 404),
            (ErrorCode::Forbidden, 403),
            (ErrorCode::InsufficientScope, 403),
            (ErrorCode::NameConflict, 409),
            (ErrorCode::DepthLimit, 422),
            (ErrorCode::ContentDestroyed, 410),
            (ErrorCode::RoleClaimsMissing, 503),
            (ErrorCode::NotImplemented, 501),
        ];
        for (code, status) in cases {
            assert_eq!(status_of(code).0.as_u16(), status, "{code:?}");
        }
    }

    #[test]
    fn retry_after_and_challenges_become_headers() {
        let err = AppError::new(ErrorCode::RoleClaimsMissing, "refresh")
            .with_retry_after(Duration::from_secs(1));
        let res = ApiError(err).into_response();
        assert_eq!(res.headers()[header::RETRY_AFTER], "1");

        let res = ApiError::new(ErrorCode::Unauthenticated, "no token").into_response();
        assert!(
            res.headers()[header::WWW_AUTHENTICATE]
                .to_str()
                .unwrap()
                .starts_with("Bearer")
        );
    }

    /// Phase 8: both shard codes are 503 problem documents with `Retry-After`; a refused
    /// transaction (`tenant_not_here`) reaches the client as `shard_unavailable`.
    #[tokio::test]
    async fn shard_codes_are_retryable_problems() {
        use http_body_util::BodyExt;
        let cases = [
            (AppError::tenant_moving(), "tenant_moving"),
            (AppError::shard_unavailable(), "shard_unavailable"),
            (AppError::tenant_not_here(), "shard_unavailable"),
        ];
        for (err, wire) in cases {
            let res = ApiError(err).into_response();
            assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE, "{wire}");
            assert_eq!(res.headers()[header::RETRY_AFTER], "5", "{wire}");
            assert_eq!(
                res.headers()[header::CONTENT_TYPE],
                "application/problem+json",
                "{wire}"
            );
            let body = res.into_body().collect().await.unwrap().to_bytes();
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["code"], wire);
            assert_eq!(body["status"], 503);
            assert!(
                !body["detail"].as_str().unwrap().contains("shard"),
                "{body}"
            );
        }
    }

    async fn body_of(err: AppError) -> (StatusCode, serde_json::Value) {
        use http_body_util::BodyExt;
        let res = ApiError(err).into_response();
        let status = res.status();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&body).unwrap())
    }

    #[tokio::test]
    async fn phase_three_codes_carry_their_extra_member() {
        use rustdrive_application::SchemaViolation;
        use rustdrive_domain::{QueryError, SubjectId};

        let (status, body) = body_of(QueryError::new(7, "unknown field `nmae`").into()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["code"], "invalid_query");
        assert_eq!(body["offset"], 7);

        let violation = SchemaViolation {
            pointer: "/status".into(),
            message: "is required".into(),
        };
        let (status, body) = body_of(AppError::schema_violation(vec![violation])).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["violations"][0]["pointer"], "/status");
        assert_eq!(body["violations"][0]["message"], "is required");

        let users = vec![SubjectId::new("bob")];
        let (status, body) = body_of(AppError::invalid_mention(users)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["code"], "invalid_mention");
        assert_eq!(body["users"], serde_json::json!(["bob"]));

        let (status, body) = body_of(AppError::new(ErrorCode::InvalidAnchor, "end < start")).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(body.get("offset").is_none() && body.get("users").is_none());
    }

    #[tokio::test]
    async fn internal_details_are_not_sent() {
        use http_body_util::BodyExt;
        let res = ApiError(AppError::internal("db password hunter2")).into_response();
        assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            res.headers()[header::CONTENT_TYPE],
            "application/problem+json"
        );
        let body = res.into_body().collect().await.unwrap().to_bytes();
        let body = String::from_utf8(body.to_vec()).unwrap();
        assert!(body.contains("\"code\":\"internal\""), "{body}");
        assert!(!body.contains("hunter2"), "{body}");
    }
}
