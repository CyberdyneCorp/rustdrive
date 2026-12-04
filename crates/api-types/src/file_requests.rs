//! Upload-only file requests: management (`/v1/folders/{folderId}/requests`,
//! `/v1/requests/{requestId}`) and the public upload side (`/v1/r/{token}`, no bearer token
//! unless the request requires sign-in).

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

/// `POST /v1/folders/{folderId}/requests` (needs `write` on the folder). Absent limits are
/// unlimited up to the deployment's caps.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateFileRequestRequest {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_file_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_files: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_total_bytes: Option<u64>,
    /// MIME types such as `application/pdf` or `image/*`, checked against the content; empty
    /// allows any type.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_mime_types: Vec<String>,
    #[serde(default)]
    pub require_sign_in: bool,
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub expires_at: Option<OffsetDateTime>,
}

/// A file request as its managers see it. The token is never part of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct FileRequest {
    pub id: Uuid,
    /// Uploads land in per-uploader subfolders of this folder.
    pub folder_id: Uuid,
    pub title: String,
    pub instructions: Option<String>,
    pub max_file_bytes: Option<u64>,
    pub max_files: Option<u32>,
    pub max_total_bytes: Option<u64>,
    pub allowed_mime_types: Vec<String>,
    pub require_sign_in: bool,
    #[serde(with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub closed_at: Option<OffsetDateTime>,
    pub upload_count: u32,
    pub total_bytes: u64,
    pub created_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// The answer to creating a request: the only time its URL and token are returned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreatedFileRequest {
    pub request: FileRequest,
    /// `<links.public_base_url>/r/<token>`, or `/r/<token>` without a base URL.
    pub url: String,
    /// 32 random bytes, base64url without padding.
    pub token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct FileRequestList {
    pub requests: Vec<FileRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

/// `PATCH /v1/requests/{requestId}`: change settings, or close with `closed: true` (the link
/// then answers 410; uploaded files stay).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpdateFileRequestRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_file_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_files: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_total_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_mime_types: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_sign_in: Option<bool>,
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub expires_at: Option<OffsetDateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<bool>,
}

/// `GET /v1/r/{token}`: what an uploader sees before uploading. Never the folder's contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PublicFileRequest {
    pub title: String,
    pub instructions: Option<String>,
    pub max_file_bytes: Option<u64>,
    pub max_files: Option<u32>,
    pub max_total_bytes: Option<u64>,
    pub allowed_mime_types: Vec<String>,
    pub require_sign_in: bool,
    #[serde(with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
}

/// `POST /v1/r/{token}/uploads`: the body is the file's bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct RequestUploadQuery {
    /// The file's name; a name already taken in the uploader's subfolder gets a suffix.
    pub name: String,
    /// Required from anonymous uploaders and shown as unverified; ignored when signed in.
    pub uploader_name: Option<String>,
}

/// All an uploader learns about an accepted upload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UploadReceipt {
    pub id: Uuid,
    pub size: u64,
    #[serde(with = "time::serde::rfc3339")]
    pub received_at: OffsetDateTime,
}
