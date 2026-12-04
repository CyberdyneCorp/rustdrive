//! Streamed, decrypted downloads (owned by W3-DOWNLOAD).

use axum::response::Response;
use rustdrive_api_types::files::ContentQuery;

use super::prelude::*;

/// Download a file's content (or an older version's with `versionId`).
///
/// Supports `Range` (one range; 206 or 416), `ETag`, `If-None-Match` and `If-Range`. Content
/// whose key was destroyed answers 410 `content_destroyed`.
#[utoipa::path(
    get,
    path = "/v1/files/{fileId}/content",
    tag = "files",
    operation_id = "downloadFile",
    params(("fileId" = Uuid, Path), ContentQuery),
    responses(
        (status = 200, description = "The whole content", body = Binary, content_type = "application/octet-stream"),
        (status = 206, description = "The requested range", body = Binary, content_type = "application/octet-stream"),
        (status = 304, description = "Not modified"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn download(
    _caller: RequireScope<Read>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiQuery(_query): ApiQuery<ContentQuery>,
) -> ApiResult<Response> {
    Err(ApiError::not_implemented("files.content"))
}
