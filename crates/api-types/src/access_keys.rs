//! Access keys and app passwords (`/v1/access-keys`, phase 4a, decision C16 of D-4a.6): the
//! credentials S3 and WebDAV clients use instead of a bearer token.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::ToSchema;
use uuid::Uuid;

/// What a credential is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AccessKeyKind {
    /// An S3 access key: the key ID signs requests (`SigV4`) with the secret.
    S3,
    /// A WebDAV app password: the key ID is the Basic username, the secret the password.
    Webdav,
}

/// `POST /v1/access-keys` (`rustdrive:write`; guests get 403).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateAccessKeyRequest {
    pub kind: AccessKeyKind,
    /// 1 to 100 characters, no control characters.
    pub label: String,
    /// Refuse every write made with this credential.
    #[serde(default)]
    pub read_only: bool,
    /// Reach only this folder's subtree. The caller must be able to read it (else 404, like
    /// any unreadable node).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_id: Option<Uuid>,
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub expires_at: Option<OffsetDateTime>,
}

/// A credential as its owner sees it. The secret is never part of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AccessKey {
    /// `RDK` and 17 base32 characters: the S3 access key ID or the WebDAV username. Also the
    /// `{id}` of `DELETE /v1/access-keys/{id}`.
    #[schema(example = "RDKABCDEFGHIJKLMNOPQ")]
    pub id: String,
    pub kind: AccessKeyKind,
    pub label: String,
    pub read_only: bool,
    pub root_id: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    /// The last successful use, updated at most once a minute.
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_used_at: Option<OffsetDateTime>,
}

/// The answer to creating a credential: the only time its secret is returned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreatedAccessKey {
    pub key: AccessKey,
    /// The S3 secret access key (40 characters) or the app password (32 characters).
    pub secret: String,
}

/// `GET /v1/access-keys`: the caller's own credentials, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AccessKeyList {
    pub keys: Vec<AccessKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_create_request_needs_only_kind_and_label() {
        let req: CreateAccessKeyRequest =
            serde_json::from_str(r#"{"kind": "webdav", "label": "laptop"}"#).unwrap();
        assert_eq!(req.kind, AccessKeyKind::Webdav);
        assert!(!req.read_only);
        assert_eq!((req.root_id, req.expires_at), (None, None));
    }
}
