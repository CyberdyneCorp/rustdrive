//! RFC 9457 problem details, with a stable machine-readable `code`.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Stable error codes. Clients branch on these, never on `title` or `detail`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// 400: malformed request, invalid name, bad or tampered page token.
    InvalidRequest,
    /// 401: missing, expired or invalid bearer token.
    Unauthenticated,
    /// 403: the token lacks the scope the endpoint needs.
    InsufficientScope,
    /// 403: the caller can read the resource but lacks the needed permission.
    Forbidden,
    /// 403: the token names no organization and no tenant was selected.
    MissingOrg,
    /// 404: no such resource, or the caller cannot read it.
    NotFound,
    /// 409: a non-trashed sibling has the same name.
    NameConflict,
    /// 409: a folder would move into itself or a descendant.
    Cycle,
    /// 409: tus `Upload-Offset` differs from the stored offset.
    OffsetMismatch,
    /// 409: the request conflicts with the resource's current state.
    Conflict,
    /// 410: the content's key was destroyed (crypto-shredded).
    ContentDestroyed,
    /// 410: the change-feed cursor is older than the retention window.
    CursorExpired,
    /// 412: `If-Match` no longer matches.
    PreconditionFailed,
    /// 413: the body is larger than this endpoint accepts.
    PayloadTooLarge,
    /// 415: the content type is not accepted here.
    UnsupportedMediaType,
    /// 416: the requested range starts beyond the content.
    RangeNotSatisfiable,
    /// 422: the operation would exceed the folder nesting limit.
    DepthLimit,
    /// 422: an `Idempotency-Key` was reused with a different request.
    IdempotencyMismatch,
    /// 500: unexpected server error.
    Internal,
    /// 500: stored content failed authentication while decrypting.
    Integrity,
    /// 501: the endpoint is part of the contract but not implemented in this build.
    NotImplemented,
    /// 503: the token carries no role claims; refresh it and retry.
    RoleClaimsMissing,
    /// 503: a dependency (the database, blob storage, the authorization service) is
    /// temporarily unavailable; retry later.
    Unavailable,
    /// 409: the change would leave the node without an owner; transfer ownership instead.
    LastOwner,
    /// 422: the role cannot be granted to this kind of subject (`detail` names the allowed
    /// roles).
    InvalidRoleForSubject,
    /// 422: the subject does not exist in this tenant.
    InvalidSubject,
    /// 410: the share link or file request expired, was revoked or closed, or reached its
    /// download limit.
    LinkGone,
    /// 429: too many attempts; retry after `Retry-After` seconds.
    RateLimited,
    /// 401: the share link needs a password, or the one sent is wrong.
    PasswordRequired,
}

/// `application/problem+json` body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Problem {
    /// URI naming the problem type (`about:blank` or a documented Rustdrive URI).
    #[serde(rename = "type")]
    pub kind: String,
    pub title: String,
    pub status: u16,
    pub code: ErrorCode,
    /// Human-readable explanation; never contains other tenants' identifiers or internals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The request ID, for support.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_serialize_snake_case() {
        let json = serde_json::to_string(&ErrorCode::RoleClaimsMissing).unwrap();
        assert_eq!(json, "\"role_claims_missing\"");
    }

    #[test]
    fn problem_uses_the_rfc_field_names() {
        let p = Problem {
            kind: "about:blank".into(),
            title: "Not Found".into(),
            status: 404,
            code: ErrorCode::NotFound,
            detail: None,
            instance: None,
        };
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v["type"], "about:blank");
        assert_eq!(v["code"], "not_found");
        assert!(v.get("detail").is_none());
    }
}
