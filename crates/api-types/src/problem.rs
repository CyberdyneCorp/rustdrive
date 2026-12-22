//! RFC 9457 problem details, with a stable machine-readable `code`.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

pub use crate::usage::QuotaScope;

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
    /// 400: the search query `q` does not parse or uses a field wrongly; `offset` is the
    /// character where the error starts.
    InvalidQuery,
    /// 422: the metadata document (or a registered schema) breaks its JSON Schema;
    /// `violations` lists each one.
    SchemaViolation,
    /// 422: the annotation or comment anchor does not fit its kind (`detail` says why).
    InvalidAnchor,
    /// 422: a comment mentions users who cannot read the file; `users` lists them.
    InvalidMention,
    /// 423: a WebDAV lock held by someone else covers the resource; retry once it is unlocked
    /// or expires.
    Locked,
    /// 422: an upload hook rejected the upload; `reason` says why (at most 1 KiB).
    HookRejected,
    /// 422: the egress guard refused the target URL (`detail` names the class only).
    EgressBlocked,
    /// 422: the WebAssembly component does not implement the supported hook world; `mismatch`
    /// says how.
    InvalidComponent,
    /// 402: the tenant's Arweave credits are below the estimate; `balance` and `required` are
    /// in winston. Nothing was reserved or uploaded.
    InsufficientCredits,
    /// 409: the confirmation token was used, expired, or confirms another request (another
    /// caller, target or parameters). Nothing happened; request a new preview.
    ConfirmationInvalid,
    /// 409: another live site uses the slug.
    SlugTaken,
    /// 503: the organization's data is being moved to another database and its writes are
    /// paused; reads keep working. Retry after `Retry-After` seconds. Nothing was written.
    TenantMoving,
    /// 503: the database that holds the organization's data is unavailable; other
    /// organizations are unaffected. Retry after `Retry-After` seconds.
    ShardUnavailable,
    /// 507: the write would take the organization past its storage limit or the caller past
    /// their storage cap. Nothing was stored; deleting files frees space.
    QuotaExceeded,
    /// 409: the organization's retention rules keep this content, so it cannot be deleted for
    /// good or made unreadable. Nothing was deleted.
    Retained,
    /// 404: the file exists and the caller may read it, but it has no thumbnail. Show its type
    /// icon instead.
    NoThumbnail,
    /// 404: AI insights are not turned on, by the operator or by your organization.
    AiOff,
    /// 404: the file exists and the caller may read it, but it has no insights. `reason` says why
    /// when an attempt made none; with `Retry-After`, they may be asked for again then.
    NoInsights,
    /// 409: the file is never sent to a model: it is below a confidential folder, or its type
    /// is not supported.
    AiNotAllowed,
    /// 429: your organization reached its daily limit of described files. `Retry-After` says
    /// when it starts again.
    AiLimit,
}

/// One place a document breaks its schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SchemaViolation {
    /// RFC 6901 JSON Pointer into the document (or the schema, at registration).
    #[schema(example = "/status")]
    pub pointer: String,
    pub message: String,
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
    /// `invalid_query`: the character offset in `q` where the error starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    /// `schema_violation`: every violation found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub violations: Option<Vec<SchemaViolation>>,
    /// `invalid_mention`: the mentioned users who cannot read the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub users: Option<Vec<String>>,
    /// `hook_rejected`: the rejecting hook's reason, control characters removed.
    /// `no_insights`: why an attempt made none, such as `no_text`, `unsupported` or `error`;
    /// absent when nobody asked for them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// `invalid_component`: how the component differs from the supported world.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mismatch: Option<String>,
    /// `insufficient_credits`: the tenant's balance, in winston.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub balance: Option<String>,
    /// `insufficient_credits`: the estimate, in winston.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required: Option<String>,
    /// `quota_exceeded`: whose limit the write would exceed, the organization's (`tenant`) or
    /// the caller's cap (`user`). Absent on the public file-request route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<QuotaScope>,
    /// `quota_exceeded`: that scope's limit, in bytes.
    #[serde(
        default,
        rename = "limitBytes",
        skip_serializing_if = "Option::is_none"
    )]
    pub limit_bytes: Option<u64>,
    /// `quota_exceeded`: the scope's stored plus reserved bytes.
    #[serde(default, rename = "usedBytes", skip_serializing_if = "Option::is_none")]
    pub used_bytes: Option<u64>,
    /// `quota_exceeded`: the bytes the write needed.
    #[serde(
        default,
        rename = "requiredBytes",
        skip_serializing_if = "Option::is_none"
    )]
    pub required_bytes: Option<u64>,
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
            offset: None,
            violations: None,
            users: None,
            reason: None,
            mismatch: None,
            balance: None,
            required: None,
            scope: None,
            limit_bytes: None,
            used_bytes: None,
            required_bytes: None,
        };
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v["type"], "about:blank");
        assert_eq!(v["code"], "not_found");
        for absent in [
            "detail",
            "offset",
            "violations",
            "users",
            "reason",
            "mismatch",
            "balance",
            "required",
        ] {
            assert!(v.get(absent).is_none(), "{absent}");
        }
    }

    #[test]
    fn extras_name_their_fields() {
        let p = Problem {
            kind: "about:blank".into(),
            title: "Unprocessable Entity".into(),
            status: 422,
            code: ErrorCode::SchemaViolation,
            detail: None,
            instance: None,
            offset: Some(4),
            violations: Some(vec![SchemaViolation {
                pointer: "/status".into(),
                message: "is required".into(),
            }]),
            users: Some(vec!["bob".into()]),
            reason: Some("no executables".into()),
            mismatch: Some("missing export".into()),
            balance: Some("5".into()),
            required: Some("8".into()),
            scope: None,
            limit_bytes: None,
            used_bytes: None,
            required_bytes: None,
        };
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v["code"], "schema_violation");
        assert_eq!(v["offset"], 4);
        assert_eq!(v["violations"][0]["pointer"], "/status");
        assert_eq!(v["users"][0], "bob");
        assert_eq!(v["reason"], "no executables");
        assert_eq!(v["mismatch"], "missing export");
        assert_eq!(v["balance"], "5");
        assert_eq!(v["required"], "8");
        assert_eq!(serde_json::from_value::<Problem>(v).unwrap(), p);
    }
}
