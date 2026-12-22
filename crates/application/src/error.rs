//! The one error type use cases and ports return.
//!
//! Each error carries a stable [`ErrorCode`]; `interfaces/http/src/error.rs` maps codes to HTTP
//! status and problem+json in one place. `detail` is safe to show clients; `source` is for logs
//! only and may name internals.

use std::borrow::Cow;
use std::fmt;
use std::time::Duration;

use rustdrive_domain::{DomainError, InsightReason, LinkGone, QueryError, RequestGone, SubjectId};

use crate::ports::blob_store::BlobError;

/// Every error code of phases 1 to 8. The wire names are stable. [`ErrorCode::Quarantined`]
/// is internal: it never reaches a client, which sees `not_found` instead (decision B9);
/// [`ErrorCode::TenantNotHere`] is internal too (`shard_unavailable` on the wire).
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
    LastOwner,
    InvalidRoleForSubject,
    InvalidSubject,
    LinkGone,
    RateLimited,
    PasswordRequired,
    Quarantined,
    InvalidQuery,
    SchemaViolation,
    InvalidAnchor,
    InvalidMention,
    /// A WebDAV lock held by someone else blocks the write (423, decision C14 of D-4a.6).
    Locked,
    /// An upload hook rejected the upload (422, decision C13 of phase 5), with its reason.
    HookRejected,
    /// The egress guard refused an outbound target (422): only the block class is shown.
    EgressBlocked,
    /// An uploaded hook component does not implement the supported world (422).
    InvalidComponent,
    /// The tenant's credits are below an Arweave upload's estimate (402, phase 6 C12).
    InsufficientCredits,
    /// A confirmation token that is reused, expired or bound to another actor, target or
    /// parameters (409, phase 6 C8). Nothing happened.
    ConfirmationInvalid,
    /// A site slug another live site uses, in any tenant (409, phase 6 C15).
    SlugTaken,
    /// The tenant is being moved between shards and its writes are fenced (503 with
    /// `Retry-After`, phase 8 T5). Reads keep working; nothing was written.
    TenantMoving,
    /// The shard that holds the tenant cannot be reached or is not ready (503 with
    /// `Retry-After`, phase 8 T13 and T23). Other tenants are unaffected.
    ShardUnavailable,
    /// The shard does not own the tenant (its residency is not `active` or `fenced`, phase 8
    /// T5): the router re-reads the placement and retries once. Internal: a client sees
    /// `shard_unavailable` instead.
    TenantNotHere,
    /// The operation would take the tenant's stored plus reserved bytes over its limit, or the
    /// acting user's over their cap (507, quotas Q16). Nothing was stored.
    QuotaExceeded,
    /// A legal hold or a minimum retention keeps the content (409, retention R6). Nothing was
    /// deleted. The answer never names a hold.
    Retained,
    /// A file the caller may read has no thumbnail: not a supported picture, refused by the
    /// decoder, or thumbnails are off (404, thumbnails TH6 and TH9).
    NoThumbnail,
    /// The operator has no model gateway enabled, or the organization has not consented to it
    /// (404, AI pipeline AI2). Nothing was sent.
    AiOff,
    /// A file the caller may read has no insights (404, AI18).
    NoInsights,
    /// The file's content is never sent: below a confidential folder, or not a supported type
    /// (409, AI3).
    AiNotAllowed,
    /// The organization asked for as many files as it may in a day (429, AI15).
    AiLimit,
}

impl ErrorCode {
    pub const ALL: [ErrorCode; 51] = [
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
        ErrorCode::LastOwner,
        ErrorCode::InvalidRoleForSubject,
        ErrorCode::InvalidSubject,
        ErrorCode::LinkGone,
        ErrorCode::RateLimited,
        ErrorCode::PasswordRequired,
        ErrorCode::Quarantined,
        ErrorCode::InvalidQuery,
        ErrorCode::SchemaViolation,
        ErrorCode::InvalidAnchor,
        ErrorCode::InvalidMention,
        ErrorCode::Locked,
        ErrorCode::HookRejected,
        ErrorCode::EgressBlocked,
        ErrorCode::InvalidComponent,
        ErrorCode::InsufficientCredits,
        ErrorCode::ConfirmationInvalid,
        ErrorCode::SlugTaken,
        ErrorCode::TenantMoving,
        ErrorCode::ShardUnavailable,
        ErrorCode::TenantNotHere,
        ErrorCode::QuotaExceeded,
        ErrorCode::Retained,
        ErrorCode::NoThumbnail,
        ErrorCode::AiOff,
        ErrorCode::NoInsights,
        ErrorCode::AiNotAllowed,
        ErrorCode::AiLimit,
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
            ErrorCode::LastOwner => "last_owner",
            ErrorCode::InvalidRoleForSubject => "invalid_role_for_subject",
            ErrorCode::InvalidSubject => "invalid_subject",
            ErrorCode::LinkGone => "link_gone",
            ErrorCode::RateLimited => "rate_limited",
            ErrorCode::PasswordRequired => "password_required",
            ErrorCode::Quarantined => "quarantined",
            ErrorCode::InvalidQuery => "invalid_query",
            ErrorCode::SchemaViolation => "schema_violation",
            ErrorCode::InvalidAnchor => "invalid_anchor",
            ErrorCode::InvalidMention => "invalid_mention",
            ErrorCode::Locked => "locked",
            ErrorCode::HookRejected => "hook_rejected",
            ErrorCode::EgressBlocked => "egress_blocked",
            ErrorCode::InvalidComponent => "invalid_component",
            ErrorCode::InsufficientCredits => "insufficient_credits",
            ErrorCode::ConfirmationInvalid => "confirmation_invalid",
            ErrorCode::SlugTaken => "slug_taken",
            ErrorCode::TenantMoving => "tenant_moving",
            ErrorCode::ShardUnavailable => "shard_unavailable",
            ErrorCode::TenantNotHere => "tenant_not_here",
            ErrorCode::QuotaExceeded => "quota_exceeded",
            ErrorCode::Retained => "retained",
            ErrorCode::NoThumbnail => "no_thumbnail",
            ErrorCode::AiOff => "ai_off",
            ErrorCode::NoInsights => "no_insights",
            ErrorCode::AiNotAllowed => "ai_not_allowed",
            ErrorCode::AiLimit => "ai_limit",
        }
    }
}

impl ErrorCode {
    /// The code a client sees: the internal codes become their public twin (`quarantined` is
    /// `not_found`, decision B9; `tenant_not_here` is `shard_unavailable`, phase 8 T5). Every
    /// interface that writes a code on the wire goes through this.
    #[must_use]
    pub fn client_facing(self) -> Self {
        match self {
            ErrorCode::Quarantined => ErrorCode::NotFound,
            ErrorCode::TenantNotHere => ErrorCode::ShardUnavailable,
            code => code,
        }
    }

    /// The 503s a client retries: a dependency, a stale token's roles, or the tenant's shard
    /// (fenced, down or refusing). Authorization never fails open, so the protocol gateways
    /// answer these as "unavailable", never as a denial.
    pub fn is_unavailable(self) -> bool {
        matches!(
            self,
            ErrorCode::Unavailable
                | ErrorCode::RoleClaimsMissing
                | ErrorCode::TenantMoving
                | ErrorCode::ShardUnavailable
                | ErrorCode::TenantNotHere
        )
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

type Source = Box<dyn std::error::Error + Send + Sync>;

/// The `Retry-After` of `tenant_moving` and `shard_unavailable` (design: fenced move).
pub const SHARD_RETRY_AFTER: Duration = Duration::from_secs(5);

/// One way a metadata document breaks its namespace's JSON Schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaViolation {
    /// RFC 6901 JSON Pointer into the document (`/status`); empty for the document itself.
    pub pointer: String,
    pub message: String,
}

/// Problem members beyond `code` and `detail` that some codes carry (decision C12). The HTTP
/// layer writes them into the problem+json body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProblemExtra {
    /// `invalid_query`: the character offset the error points at.
    Offset(usize),
    /// `schema_violation`: every violation found.
    Violations(Vec<SchemaViolation>),
    /// `invalid_mention`: the mentioned users who are not members or cannot read the file.
    Users(Vec<SubjectId>),
    /// `hook_rejected`: the hook's sanitized reason (at most 1 KiB).
    Reason(String),
    /// `invalid_component`: how the component differs from the supported world.
    Mismatch(String),
    /// `insufficient_credits`: the tenant's balance and the estimate, in winston.
    Credits { balance: u64, required: u64 },
    /// `quota_exceeded`: the scope, its limit, its stored plus reserved bytes and the bytes
    /// the operation needed (quotas Q16).
    Quota(rustdrive_domain::Refusal),
}

/// A failed use case or port call.
#[derive(Debug, thiserror::Error)]
#[error("{code}: {detail}")]
pub struct AppError {
    code: ErrorCode,
    detail: Cow<'static, str>,
    retry_after: Option<Duration>,
    extra: Option<ProblemExtra>,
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
            extra: None,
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

    /// A dependency failed transiently; clients may retry.
    pub fn unavailable(detail: impl Into<Cow<'static, str>>) -> Self {
        Self::new(ErrorCode::Unavailable, detail)
    }

    /// 410: a share link that no longer works, for `reason`.
    pub fn link_gone(reason: LinkGone) -> Self {
        let detail = match reason {
            LinkGone::DownloadCapReached => "the link's download limit is reached",
            LinkGone::Expired
            | LinkGone::Revoked
            | LinkGone::CreatorLostAccess
            | LinkGone::NodeGone => "the link is no longer available",
        };
        Self::new(ErrorCode::LinkGone, detail)
    }

    /// 410: a file request that no longer accepts uploads.
    pub fn request_gone(reason: RequestGone) -> Self {
        let detail = match reason {
            RequestGone::Expired => "the file request has expired",
            RequestGone::Closed => "the file request is closed",
        };
        Self::new(ErrorCode::LinkGone, detail)
    }

    /// 501: `what` arrives with a later work stream.
    pub fn not_implemented(what: &'static str) -> Self {
        Self::new(
            ErrorCode::NotImplemented,
            format!("{what} is not implemented in this build"),
        )
    }

    /// 423: a WebDAV lock held by someone else covers the node (decision C14 of D-4a.6).
    pub fn locked() -> Self {
        Self::new(
            ErrorCode::Locked,
            "the item is locked by another user; retry once the lock is released",
        )
    }

    /// 503 `tenant_moving` with `Retry-After`: the tenant's writes are fenced while it moves
    /// to another shard (phase 8 T5, T16). The detail names no shard.
    pub fn tenant_moving() -> Self {
        Self::new(
            ErrorCode::TenantMoving,
            "the organization's data is being moved; writes resume shortly, retry later",
        )
        .with_retry_after(SHARD_RETRY_AFTER)
    }

    /// 503 `shard_unavailable` with `Retry-After`: the database that holds the tenant is down
    /// or not ready (phase 8 T13, T23). The detail names no shard.
    pub fn shard_unavailable() -> Self {
        Self::new(
            ErrorCode::ShardUnavailable,
            "the organization's data is temporarily unavailable; retry later",
        )
        .with_retry_after(SHARD_RETRY_AFTER)
    }

    /// `tenant_not_here`: the shard refused a transaction for a tenant it does not own (phase
    /// 8 T5). Internal: the router retries once, and a client sees `shard_unavailable`.
    pub fn tenant_not_here() -> Self {
        Self::new(
            ErrorCode::TenantNotHere,
            "the organization's data is temporarily unavailable; retry later",
        )
        .with_retry_after(SHARD_RETRY_AFTER)
    }

    /// 429 with `Retry-After`.
    pub fn rate_limited(retry_after: Duration) -> Self {
        Self::new(ErrorCode::RateLimited, "too many requests; retry later")
            .with_retry_after(retry_after)
    }

    /// 400 `invalid_query` with the offset the query error points at.
    pub fn invalid_query(err: QueryError) -> Self {
        let mut e = Self::new(ErrorCode::InvalidQuery, err.message);
        e.extra = Some(ProblemExtra::Offset(err.offset));
        e
    }

    /// 422 `schema_violation` listing every violation.
    pub fn schema_violation(violations: Vec<SchemaViolation>) -> Self {
        let mut e = Self::new(
            ErrorCode::SchemaViolation,
            "the document does not match the namespace's schema",
        );
        e.extra = Some(ProblemExtra::Violations(violations));
        e
    }

    /// 422 `invalid_mention` naming the users who cannot be mentioned: not members of the
    /// tenant, or without `read` on the file. A mention never implies sharing.
    pub fn invalid_mention(users: Vec<SubjectId>) -> Self {
        let mut e = Self::new(
            ErrorCode::InvalidMention,
            "mentioned users must be members of the tenant who can read the file",
        );
        e.extra = Some(ProblemExtra::Users(users));
        e
    }

    /// 422 `hook_rejected`: an upload hook refused the upload. `reason` must already be
    /// sanitized ([`rustdrive_domain::sanitize_reason`]); it is shown to the uploader.
    pub fn hook_rejected(reason: impl Into<String>) -> Self {
        let reason = reason.into();
        let mut e = Self::new(ErrorCode::HookRejected, reason.clone());
        e.extra = Some(ProblemExtra::Reason(reason));
        e
    }

    /// 422 `egress_blocked`: the egress guard refused a target. Only the block class is
    /// named, never the resolved address.
    pub fn egress_blocked(class: rustdrive_domain::BlockClass) -> Self {
        Self::new(
            ErrorCode::EgressBlocked,
            format!("the target is not allowed: {class}"),
        )
    }

    /// 422 `invalid_component`: the WebAssembly component does not match the supported
    /// world; `mismatch` says how.
    pub fn invalid_component(mismatch: impl Into<String>) -> Self {
        let mut e = Self::new(
            ErrorCode::InvalidComponent,
            "the component does not implement the supported hook world",
        );
        e.extra = Some(ProblemExtra::Mismatch(mismatch.into()));
        e
    }

    /// 402 `insufficient_credits`: the balance is below the estimate (phase 6 C12). Nothing
    /// was reserved or uploaded.
    pub fn insufficient_credits(
        balance: rustdrive_domain::Winston,
        required: rustdrive_domain::Winston,
    ) -> Self {
        let mut e = Self::new(
            ErrorCode::InsufficientCredits,
            "the tenant's Arweave credits are below the estimated cost",
        );
        e.extra = Some(ProblemExtra::Credits {
            balance: balance.get(),
            required: required.get(),
        });
        e
    }

    /// 507 `quota_exceeded`: the operation would exceed the tenant's limit or the acting
    /// user's cap (quotas Q16). Nothing was stored; deleting frees space.
    pub fn quota_exceeded(refusal: rustdrive_domain::Refusal) -> Self {
        let detail = match refusal.scope {
            rustdrive_domain::QuotaScope::Tenant => format!(
                "the organization's storage limit is reached: {} of {} bytes free, {} needed",
                refusal.free_bytes(),
                refusal.limit_bytes,
                refusal.required_bytes
            ),
            rustdrive_domain::QuotaScope::User => format!(
                "your storage cap is reached: {} of {} bytes free, {} needed",
                refusal.free_bytes(),
                refusal.limit_bytes,
                refusal.required_bytes
            ),
        };
        let mut e = Self::new(ErrorCode::QuotaExceeded, detail);
        e.extra = Some(ProblemExtra::Quota(refusal));
        e
    }

    /// 507 `quota_exceeded` for an anonymous uploader (a file request): no scope, no figures
    /// (file-requests spec).
    pub fn quota_exceeded_anonymous() -> Self {
        Self::new(
            ErrorCode::QuotaExceeded,
            "the file request cannot accept files now",
        )
    }

    /// The refusal of a `quota_exceeded` error.
    pub fn quota_refusal(&self) -> Option<rustdrive_domain::Refusal> {
        match &self.extra {
            Some(ProblemExtra::Quota(refusal)) => Some(*refusal),
            _ => None,
        }
    }

    /// 409 `retained`: the organization must keep the content (retention R6). The text is the
    /// same whatever keeps it, so it never reveals a legal hold.
    pub fn retained() -> Self {
        Self::new(
            ErrorCode::Retained,
            "this content is kept by your organization's retention rules",
        )
    }

    /// 404 `no_thumbnail`: the caller may read the file, which has no thumbnail (thumbnails
    /// TH6). Only for a readable file: without access the answer stays `not_found`.
    pub fn no_thumbnail() -> Self {
        Self::new(ErrorCode::NoThumbnail, "the file has no thumbnail")
    }

    /// 404 `ai_off`: no gateway is enabled, or the organization has not consented (AI2).
    pub fn ai_off() -> Self {
        Self::new(ErrorCode::AiOff, "AI insights are not turned on")
    }

    /// 404 `no_insights`: the caller may read the file, which has none (AI18). Only for a
    /// readable file: without access the answer stays `not_found`.
    pub fn no_insights() -> Self {
        Self::new(ErrorCode::NoInsights, "the file has no insights")
    }

    /// 404 `no_insights` after an attempt that made none, with the machine-readable `reason`.
    pub fn no_insights_for(reason: InsightReason) -> Self {
        let mut e = Self::no_insights();
        e.extra = Some(ProblemExtra::Reason(reason.as_str().to_owned()));
        e
    }

    /// 409 `ai_not_allowed`: the file may not be sent to a model (AI3).
    pub fn ai_not_allowed() -> Self {
        Self::new(
            ErrorCode::AiNotAllowed,
            "this file cannot be described: it is in a confidential folder or its type is not \
             supported",
        )
    }

    /// 429 `ai_limit` with `Retry-After`: the organization's daily files are used up (AI15).
    pub fn ai_limit(retry_after: Duration) -> Self {
        Self::new(
            ErrorCode::AiLimit,
            "your organization reached its daily limit of described files",
        )
        .with_retry_after(retry_after)
    }

    /// 409 `confirmation_invalid`: the token was used, expired, or confirms another request
    /// (phase 6 C8). The detail never says which, so a token cannot be probed.
    pub fn confirmation_invalid() -> Self {
        Self::new(
            ErrorCode::ConfirmationInvalid,
            "the confirmation token is invalid, used or expired; request a new preview",
        )
    }

    /// 409 `slug_taken`: another live site uses the slug (phase 6 C15).
    pub fn slug_taken() -> Self {
        Self::new(ErrorCode::SlugTaken, "another site uses this slug")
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

    /// The code-specific problem members, if any.
    pub fn extra(&self) -> Option<&ProblemExtra> {
        self.extra.as_ref()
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
            DomainError::CrossTenant => ErrorCode::InvalidSubject,
            DomainError::InvalidRoleForSubject { .. } => ErrorCode::InvalidRoleForSubject,
            DomainError::LastOwner => ErrorCode::LastOwner,
            DomainError::NamespaceNotWritable => ErrorCode::Forbidden,
            DomainError::DocumentTooLarge { .. } | DomainError::AnnotationBodyTooLarge { .. } => {
                ErrorCode::PayloadTooLarge
            }
            DomainError::InvalidAnchor(_) => ErrorCode::InvalidAnchor,
            DomainError::InvalidName(_)
            | DomainError::NotAFolder(_)
            | DomainError::CrossDrive
            | DomainError::DriveRoot
            | DomainError::RebacRequest(_)
            | DomainError::InvalidNamespace(_)
            | DomainError::InvalidDocument(_)
            | DomainError::InvalidAnnotationBody
            | DomainError::InvalidLabel(_)
            | DomainError::InvalidComment(_)
            | DomainError::TooManyMentions { .. }
            | DomainError::NotAFile
            | DomainError::InvalidKeyPath
            | DomainError::UnknownField
            | DomainError::InvalidCredential(_)
            | DomainError::InvalidSlug
            | DomainError::InvalidLockToken
            | DomainError::InvalidWebhook(_)
            | DomainError::UndeliverableKind(_)
            | DomainError::InvalidHookBinding(_)
            | DomainError::InvalidAllowlist(_)
            | DomainError::InvalidCid
            | DomainError::InvalidAmount
            | DomainError::InvalidArweaveId
            | DomainError::InvalidAnchoringInterval { .. }
            | DomainError::InvalidSiteSlug(_)
            | DomainError::InvalidSitePath(_)
            | DomainError::InvalidRetentionPolicy(_)
            | DomainError::InvalidLegalHold(_) => ErrorCode::InvalidRequest,
        };
        let detail = match &err {
            // The node ID is the caller's own; still, keep details generic.
            DomainError::NotAFolder(_) => "the parent is not a folder".to_owned(),
            other => other.to_string(),
        };
        AppError::new(code, detail)
    }
}

impl From<QueryError> for AppError {
    fn from(err: QueryError) -> Self {
        AppError::invalid_query(err)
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
    fn phase_two_codes_are_present_and_sharing_rules_map_to_them() {
        for name in [
            "unavailable",
            "last_owner",
            "invalid_role_for_subject",
            "invalid_subject",
            "link_gone",
            "rate_limited",
            "password_required",
            "quarantined",
        ] {
            assert!(ErrorCode::ALL.iter().any(|c| c.as_str() == name), "{name}");
        }
        let e: AppError = DomainError::LastOwner.into();
        assert_eq!(e.code(), ErrorCode::LastOwner);
        let e: AppError = DomainError::CrossTenant.into();
        assert_eq!(e.code(), ErrorCode::InvalidSubject);
        let e: AppError = DomainError::InvalidRoleForSubject {
            subject: "org",
            allowed: &[rustdrive_domain::ShareRole::Viewer],
        }
        .into();
        assert_eq!(e.code(), ErrorCode::InvalidRoleForSubject);
        assert!(e.detail().contains("viewer"), "names the allowed roles");
    }

    #[test]
    fn shard_codes_are_retryable_and_name_no_shard() {
        for (e, name) in [
            (AppError::tenant_moving(), "tenant_moving"),
            (AppError::shard_unavailable(), "shard_unavailable"),
            (AppError::tenant_not_here(), "tenant_not_here"),
        ] {
            assert_eq!(e.code().as_str(), name);
            assert_eq!(e.retry_after(), Some(SHARD_RETRY_AFTER), "{name}");
            assert!(!e.detail().contains("shard"), "{name}: {}", e.detail());
        }
    }

    #[test]
    fn internal_codes_reach_clients_as_their_public_twin() {
        assert_eq!(ErrorCode::Quarantined.client_facing(), ErrorCode::NotFound);
        assert_eq!(
            ErrorCode::TenantNotHere.client_facing(),
            ErrorCode::ShardUnavailable
        );
        for code in ErrorCode::ALL {
            let public = code.client_facing();
            assert_eq!(public.client_facing(), public, "{code:?}");
            if !matches!(code, ErrorCode::Quarantined | ErrorCode::TenantNotHere) {
                assert_eq!(public, code);
            }
        }
    }

    #[test]
    fn link_and_rate_errors_carry_their_code_and_retry_time() {
        assert_eq!(
            AppError::link_gone(LinkGone::Expired).code(),
            ErrorCode::LinkGone
        );
        assert_eq!(
            AppError::request_gone(RequestGone::Closed).code(),
            ErrorCode::LinkGone
        );
        let e = AppError::rate_limited(Duration::from_secs(7));
        assert_eq!(
            (e.code(), e.retry_after()),
            (ErrorCode::RateLimited, Some(Duration::from_secs(7)))
        );
    }

    #[test]
    fn phase_three_codes_carry_their_problem_members() {
        for name in [
            "invalid_query",
            "schema_violation",
            "invalid_anchor",
            "invalid_mention",
        ] {
            assert!(ErrorCode::ALL.iter().any(|c| c.as_str() == name), "{name}");
        }
        let e: AppError = QueryError::new(17, "unclosed parenthesis").into();
        assert_eq!(e.code(), ErrorCode::InvalidQuery);
        assert_eq!(e.detail(), "unclosed parenthesis");
        assert_eq!(e.extra(), Some(&ProblemExtra::Offset(17)));
        let violation = SchemaViolation {
            pointer: "/status".into(),
            message: "not one of draft, signed".into(),
        };
        let e = AppError::schema_violation(vec![violation.clone()]);
        assert_eq!(e.extra(), Some(&ProblemExtra::Violations(vec![violation])));
        let e = AppError::invalid_mention(vec![SubjectId::new("mallory")]);
        assert_eq!(e.code(), ErrorCode::InvalidMention);
        assert_eq!(
            e.extra(),
            Some(&ProblemExtra::Users(vec![SubjectId::new("mallory")]))
        );
        assert_eq!(AppError::not_found().extra(), None);
    }

    #[test]
    fn metadata_and_annotation_rules_map_to_their_codes() {
        let cases = [
            (DomainError::NamespaceNotWritable, ErrorCode::Forbidden),
            (
                DomainError::DocumentTooLarge { max: 65_536 },
                ErrorCode::PayloadTooLarge,
            ),
            (
                DomainError::InvalidAnchor(rustdrive_domain::AnchorError::Reversed),
                ErrorCode::InvalidAnchor,
            ),
            (
                DomainError::InvalidNamespace("x"),
                ErrorCode::InvalidRequest,
            ),
            (DomainError::NotAFile, ErrorCode::InvalidRequest),
            (
                DomainError::InvalidAnnotationBody,
                ErrorCode::InvalidRequest,
            ),
            (
                DomainError::AnnotationBodyTooLarge { max: 32_768 },
                ErrorCode::PayloadTooLarge,
            ),
            (
                DomainError::TooManyMentions { max: 20 },
                ErrorCode::InvalidRequest,
            ),
        ];
        for (err, code) in cases {
            let e: AppError = err.into();
            assert_eq!(e.code(), code, "{e}");
        }
    }

    #[test]
    fn phase_five_codes_carry_their_problem_members() {
        for name in ["hook_rejected", "egress_blocked", "invalid_component"] {
            assert!(ErrorCode::ALL.iter().any(|c| c.as_str() == name), "{name}");
        }
        let e = AppError::hook_rejected("missing invoice number");
        assert_eq!(e.code(), ErrorCode::HookRejected);
        assert_eq!(e.detail(), "missing invoice number");
        assert_eq!(
            e.extra(),
            Some(&ProblemExtra::Reason("missing invoice number".into()))
        );
        let e = AppError::egress_blocked(rustdrive_domain::BlockClass::PrivateAddress);
        assert_eq!(e.code(), ErrorCode::EgressBlocked);
        assert!(e.detail().contains("private_address"), "{e}");
        let e = AppError::invalid_component("missing export rustdrive:hooks/upload-hook");
        assert_eq!(e.code(), ErrorCode::InvalidComponent);
        assert_eq!(
            e.extra(),
            Some(&ProblemExtra::Mismatch(
                "missing export rustdrive:hooks/upload-hook".into()
            ))
        );
    }

    #[test]
    fn phase_six_codes_carry_their_problem_members() {
        use rustdrive_domain::Winston;
        let e = AppError::insufficient_credits(Winston::new(5), Winston::new(8));
        assert_eq!(e.code().as_str(), "insufficient_credits");
        assert_eq!(
            e.extra(),
            Some(&ProblemExtra::Credits {
                balance: 5,
                required: 8
            })
        );
        assert_eq!(
            AppError::confirmation_invalid().code().as_str(),
            "confirmation_invalid"
        );
        assert_eq!(AppError::slug_taken().code().as_str(), "slug_taken");
        let e: AppError = DomainError::InvalidSiteSlug("this slug is reserved").into();
        assert_eq!(e.code(), ErrorCode::InvalidRequest);
    }

    #[test]
    fn a_retention_refusal_has_its_code_and_reveals_no_hold() {
        let e = AppError::retained();
        assert_eq!(e.code(), ErrorCode::Retained);
        assert_eq!(e.code().as_str(), "retained");
        assert_eq!(e.code().client_facing(), ErrorCode::Retained);
        assert!(!e.detail().contains("hold"), "{}", e.detail());
        assert!(e.extra().is_none() && e.retry_after().is_none());
        for err in [
            DomainError::InvalidRetentionPolicy("x"),
            DomainError::InvalidLegalHold("x"),
        ] {
            assert_eq!(AppError::from(err).code(), ErrorCode::InvalidRequest);
        }
    }

    #[test]
    fn a_missing_thumbnail_has_its_own_code() {
        let e = AppError::no_thumbnail();
        assert_eq!(e.code(), ErrorCode::NoThumbnail);
        assert_eq!(e.code().as_str(), "no_thumbnail");
        assert_eq!(e.code().client_facing(), ErrorCode::NoThumbnail);
        assert!(!e.code().is_unavailable());
        assert!(e.extra().is_none() && e.retry_after().is_none());
    }

    #[test]
    fn ai_refusals_have_their_own_codes() {
        let day = Duration::from_hours(24);
        let cases = [
            (AppError::ai_off(), ErrorCode::AiOff, "ai_off", None),
            (
                AppError::no_insights(),
                ErrorCode::NoInsights,
                "no_insights",
                None,
            ),
            (
                AppError::ai_not_allowed(),
                ErrorCode::AiNotAllowed,
                "ai_not_allowed",
                None,
            ),
            (
                AppError::ai_limit(day),
                ErrorCode::AiLimit,
                "ai_limit",
                Some(day),
            ),
        ];
        for (error, code, wire, retry_after) in cases {
            assert_eq!(error.code(), code);
            assert_eq!(code.as_str(), wire);
            assert_eq!(code.client_facing(), code, "{wire}");
            assert!(!code.is_unavailable() && error.extra().is_none(), "{wire}");
            assert_eq!(error.retry_after(), retry_after, "{wire}");
        }
    }

    #[test]
    fn internal_errors_hide_their_source_from_the_detail() {
        let e = AppError::internal("db at 10.0.0.5 refused");
        assert_eq!(e.detail(), "internal error");
        assert!(std::error::Error::source(&e).is_some());
    }
}
