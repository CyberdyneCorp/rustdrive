//! Files, folders and shortcuts (`/v1/files`, `/v1/trash`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::labels::Label;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    File,
    Folder,
    Shortcut,
}

/// A file, folder or shortcut. With `fields=`, only the requested properties are present.
#[expect(
    clippy::struct_excessive_bools,
    reason = "the wire shape: independent flags of the API's file resource"
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct File {
    pub id: Uuid,
    pub name: String,
    pub kind: FileKind,
    pub drive_id: Uuid,
    /// Absent only for a drive's root folder.
    pub parent_id: Option<Uuid>,
    pub mime_type: Option<String>,
    /// Size of the current version in bytes; 0 for folders and shortcuts.
    pub size: u64,
    /// Changes on every change of the node; send it in `If-Match`.
    pub etag: String,
    pub current_version_id: Option<Uuid>,
    /// For shortcuts: the node it points to. Following it needs access to the target.
    pub shortcut_target_id: Option<Uuid>,
    pub description: Option<String>,
    /// Starred by the caller (stars are per user).
    pub starred: bool,
    pub trashed: bool,
    #[serde(with = "time::serde::rfc3339::option")]
    pub trashed_at: Option<OffsetDateTime>,
    /// Folders only: uploads below it use random keys and never dedup.
    pub confidential: bool,
    /// Whether `GET /v1/files/{fileId}/thumbnail` may be asked: thumbnails are on and the
    /// file's type and size qualify. A promise of an attempt, not of a picture.
    #[serde(default)]
    pub has_thumbnail: bool,
    /// Whether the caller may ask for the file's AI insights with
    /// `POST /v1/files/{fileId}/insights`: they are on, the caller may write the file, its type
    /// and size are supported, and it is neither in the trash nor below a confidential folder.
    #[serde(default)]
    pub can_describe: bool,
    pub created_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub modified_at: OffsetDateTime,
    /// Expansion: present only when `fields` names `labels` (get, listing and search).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<Label>>,
    /// Expansion: present only when `fields` names `metadata` (`GET /v1/files/{fileId}`), the
    /// documents of every namespace the caller may read, by namespace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<HashMap<String, Object>>)]
    pub metadata: Option<BTreeMap<String, Value>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct FileList {
    pub files: Vec<File>,
    /// Absent on the last page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

/// What `POST /v1/files` with a JSON body creates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CreateKind {
    Folder,
    Shortcut,
}

/// `POST /v1/files` (JSON): create a folder or shortcut.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateFileRequest {
    pub name: String,
    pub parent_id: Uuid,
    pub kind: CreateKind,
    /// Required for shortcuts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortcut_target_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// `POST /v1/files?uploadType=media`: simple upload of at most 32 MiB. The body is the file's
/// bytes and its `Content-Type` is the file's MIME type. Send either `parentId` and `name` (new
/// file) or `fileId` (new version of that file).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct SimpleUploadQuery {
    /// Must be `media`; selects the upload instead of the JSON create.
    pub upload_type: UploadType,
    pub parent_id: Option<Uuid>,
    pub name: Option<String>,
    pub file_id: Option<Uuid>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UploadType {
    Media,
}

/// `PATCH /v1/files/{fileId}`: rename, move, star, describe, or mark confidential. Absent
/// properties stay unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpdateFileRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// New parent folder in the same drive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starred: Option<bool>,
    /// An empty string clears the description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Folders only; needs manage access.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidential: Option<bool>,
}

/// `POST /v1/files/{fileId}/copy`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CopyFileRequest {
    /// Defaults to the source's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Defaults to the source's parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<Uuid>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum OrderBy {
    #[default]
    Name,
    ModifiedTime,
    Size,
    /// Search only (`q`); a folder listing answers 400.
    CreatedTime,
}

/// `GET /v1/files`: list a folder's children (`parentId`) or search (`q`); exactly one of the
/// two (400 `invalid_request` otherwise).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct ListFilesQuery {
    /// The folder to list.
    pub parent_id: Option<Uuid>,
    /// A search query in the filter language (`x-filter-fields` lists its fields), e.g.
    /// `mime = "application/pdf" AND metadata.legal.contract.status = "signed"`. Results come
    /// from every drive and share the caller reads, newest change first by default; no total
    /// is returned. At most 2,000 characters and 20 terms (400 `invalid_query` otherwise).
    pub q: Option<String>,
    /// `createdTime` is for search only.
    pub order_by: Option<OrderBy>,
    /// Reverse the order within each group.
    pub descending: Option<bool>,
    /// List folders before files (default `true`). Not with `q`.
    pub folders_first: Option<bool>,
    /// List trashed children instead of live ones. Not with `q`: use the `trashed` term.
    pub trashed: Option<bool>,
    /// 1 to 1000, default 100; with `q`, 1 to 100, default 50.
    pub page_size: Option<u16>,
    pub page_token: Option<String>,
    /// Comma-separated properties to return, e.g. `id,name`.
    pub fields: Option<String>,
}

/// `GET /v1/files/{fileId}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct GetFileQuery {
    pub fields: Option<String>,
}

/// `GET /v1/files/{fileId}/content`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct ContentQuery {
    /// A specific version; the current one by default.
    pub version_id: Option<Uuid>,
}

/// `DELETE /v1/trash`: what happened to the items that were in the trash.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct EmptiedTrash {
    /// Items deleted for good; a folder trashed as a whole counts once.
    pub deleted: u64,
    /// Items left in the trash because the organization's retention rules keep them.
    pub kept: u64,
}

/// `GET /v1/trash` and `DELETE /v1/trash`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct TrashQuery {
    pub drive_id: Uuid,
    pub page_size: Option<u16>,
    pub page_token: Option<String>,
}
