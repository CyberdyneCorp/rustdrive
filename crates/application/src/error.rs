//! The one error type use cases and ports return.
//!
//! Each error carries a stable [`ErrorCode`]; `interfaces/http/src/error.rs` maps codes to HTTP
//! status and problem+json in one place. `detail` is safe to show clients; `source` is for logs
//! only and may name internals.

use std::borrow::Cow;
use std::fmt;
use std::time::Duration;

use rustdrive_domain::DomainError;

use crate::ports::blob_store::BlobError;

/// Every error code of phase 1. The wire names are stable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    InvalidRequest,
    Unauthenticated,
    InsufficientScope,
    Forbidden,
    MissingOrg,
    NotFound,
    NameConflict,
    Cycle,
    OffsetMismatch,
    Conflict,
    ContentDestroyed,
    CursorExpired,
    PreconditionFailed,
    PayloadTooLarge,
    UnsupportedMediaType,
    RangeNotSatisfiable,
    DepthLimit,
    IdempotencyMismatch,
    Internal,
    Integrity,
    NotImplemented,
    RoleClaimsMissing,
    Unavailable,
}

impl ErrorCode {
    pub const ALL: [ErrorCode; 23] = [
        ErrorCode::InvalidRequest,
        ErrorCode::Unauthenticated,
        ErrorCode::InsufficientScope,
        ErrorCode::Forbidden,
        ErrorCode::MissingOrg,
        ErrorCode::NotFound,
        ErrorCode::NameConflict,
        ErrorCode::Cycle,
        ErrorCode::OffsetMismatch,
        ErrorCode::Conflict,
        ErrorCode::ContentDestroyed,
        ErrorCode::CursorExpired,
        ErrorCode::PreconditionFailed,
        ErrorCode::PayloadTooLarge,
        ErrorCode::UnsupportedMediaType,
        ErrorCode::RangeNotSatisfiable,
        ErrorCode::DepthLimit,
        ErrorCode::IdempotencyMismatch,
        ErrorCode::Internal,
        ErrorCode::Integrity,
        ErrorCode::NotImplemented,
        ErrorCode::RoleClaimsMissing,
        ErrorCode::Unavailable,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::InvalidRequest => "invalid_request",
            ErrorCode::Unauthenticated => "unauthenticated",
            ErrorCode::InsufficientScope => "insufficient_scope",
            ErrorCode::Forbidden => "forbidden",
            ErrorCode::MissingOrg => "missing_org",
            ErrorCode::NotFound => "not_found",
            ErrorCode::NameConflict => "name_conflict",
            ErrorCode::Cycle => "cycle",
            ErrorCode::OffsetMismatch => "offset_mismatch",
            ErrorCode::Conflict => "conflict",
            ErrorCode::ContentDestroyed => "content_destroyed",
            ErrorCode::CursorExpired => "cursor_expired",
            ErrorCode::PreconditionFailed => "precondition_failed",
            ErrorCode::PayloadTooLarge => "payload_too_large",
            ErrorCode::UnsupportedMediaType => "unsupported_media_type",
            ErrorCode::RangeNotSatisfiable => "range_not_satisfiable",
            ErrorCode::DepthLimit => "depth_limit",
            ErrorCode::IdempotencyMismatch => "idempotency_mismatch",
            ErrorCode::Internal => "internal",
            ErrorCode::Integrity => "integrity",
            ErrorCode::NotImplemented => "not_implemented",
            ErrorCode::RoleClaimsMissing => "role_claims_missing",
            ErrorCode::Unavailable => "unavailable",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

type Source = Box<dyn std::error::Error + Send + Sync>;

/// A failed use case or port call.
#[derive(Debug, thiserror::Error)]
#[error("{code}: {detail}")]
pub struct AppError {
    code: ErrorCode,
    detail: Cow<'static, str>,
    retry_after: Option<Duration>,
    #[source]
    source: Option<Source>,
}

impl AppError {
    /// `detail` is shown to clients: never put internals or other tenants' data in it.
    pub fn new(code: ErrorCode, detail: impl Into<Cow<'static, str>>) -> Self {
        Self {
            code,
            detail: detail.into(),
            retry_after: None,
            source: None,
        }
    }

    /// The same answer for "does not exist" and "you cannot read it" (decision A15).
    pub fn not_found() -> Self {
        Self::new(ErrorCode::NotFound, "the resource does not exist")
    }

    pub fn forbidden(detail: impl Into<Cow<'static, str>>) -> Self {
        Self::new(ErrorCode::Forbidden, detail)
    }

    pub fn invalid(detail: impl Into<Cow<'static, str>>) -> Self {
        Self::new(ErrorCode::InvalidRequest, detail)
    }

    pub fn conflict(detail: impl Into<Cow<'static, str>>) -> Self {
        Self::new(ErrorCode::Conflict, detail)
    }

    /// A contract endpoint or port method that this build does not implement yet.
    pub fn not_implemented(what: &'static str) -> Self {
        Self::new(
            ErrorCode::NotImplemented,
            format!("{what} is not implemented in this build"),
        )
    }

    /// A dependency failed transiently; clients may retry.
    pub fn unavailable(detail: impl Into<Cow<'static, str>>) -> Self {
        Self::new(ErrorCode::Unavailable, detail)
    }

    /// An unexpected failure. The client sees a generic message; `source` goes to the logs.
    pub fn internal(source: impl Into<Source>) -> Self {
        Self::new(ErrorCode::Internal, "internal error").with_source(source)
    }

    #[must_use]
    pub fn with_source(mut self, source: impl Into<Source>) -> Self {
        self.source = Some(source.into());
        self
    }

    /// Sets `Retry-After` on the response (503s).
    #[must_use]
    pub fn with_retry_after(mut self, after: Duration) -> Self {
        self.retry_after = Some(after);
        self
    }

    pub fn code(&self) -> ErrorCode {
        self.code
    }

    pub fn detail(&self) -> &str {
        &self.detail
    }

    pub fn retry_after(&self) -> Option<Duration> {
        self.retry_after
    }

    pub fn is(&self, code: ErrorCode) -> bool {
        self.code == code
    }
}

impl From<DomainError> for AppError {
    fn from(err: DomainError) -> Self {
        let code = match err {
            DomainError::NameConflict => ErrorCode::NameConflict,
            DomainError::Cycle => ErrorCode::Cycle,
            DomainError::DepthLimit { .. } => ErrorCode::DepthLimit,
            DomainError::TrashState => ErrorCode::Conflict,
            DomainError::InvalidName(_)
            | DomainError::NotAFolder(_)
            | DomainError::CrossDrive
            | DomainError::DriveRoot => ErrorCode::InvalidRequest,
        };
        let detail = match &err {
            // The node ID is the caller's own; still, keep details generic.
            DomainError::NotAFolder(_) => "the parent is not a folder".to_owned(),
            other => other.to_string(),
        };
        AppError::new(code, detail)
    }
}

impl From<BlobError> for AppError {
    fn from(err: BlobError) -> Self {
        match err {
            BlobError::RangeNotSatisfiable => {
                AppError::new(ErrorCode::RangeNotSatisfiable, "range not satisfiable")
            }
            BlobError::Transport(_) => {
                AppError::unavailable("blob storage is unavailable").with_source(err)
            }
            other => AppError::internal(other),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_have_unique_wire_names() {
        let mut names: Vec<_> = ErrorCode::ALL.iter().map(|c| c.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), ErrorCode::ALL.len());
    }

    #[test]
    fn phase_one_codes_are_present() {
        for name in [
            "not_found",
            "name_conflict",
            "cycle",
            "depth_limit",
            "precondition_failed",
            "insufficient_scope",
            "forbidden",
            "content_destroyed",
            "cursor_expired",
            "offset_mismatch",
            "payload_too_large",
            "idempotency_mismatch",
            "role_claims_missing",
            "missing_org",
            "integrity",
        ] {
            assert!(ErrorCode::ALL.iter().any(|c| c.as_str() == name), "{name}");
        }
    }

    #[test]
    fn domain_errors_map_to_codes() {
        let e: AppError = DomainError::DepthLimit { max: 14 }.into();
        assert_eq!(e.code(), ErrorCode::DepthLimit);
        assert!(e.detail().contains("14"));
        let e: AppError = DomainError::Cycle.into();
        assert_eq!(e.code(), ErrorCode::Cycle);
    }

    #[test]
    fn internal_errors_hide_their_source_from_the_detail() {
        let e = AppError::internal("db at 10.0.0.5 refused");
        assert_eq!(e.detail(), "internal error");
        assert!(std::error::Error::source(&e).is_some());
    }
}
