//! Resumable uploads, tus 1.0 with the creation and termination extensions (owned by
//! W3-UPLOAD).
//!
//! Every chunk but the last must be a multiple of 5 MiB (decision A7, advertised in the
//! `Rustdrive-Chunk-Multiple` header of `OPTIONS`).

use axum::body::Body;
use axum::response::Response;

use super::prelude::*;

/// Discover the tus protocol version, extensions, size limit and chunk multiple.
#[utoipa::path(
    options,
    path = "/v1/uploads",
    tag = "uploads",
    operation_id = "uploadOptions",
    responses(
        (status = 204, description = "tus capabilities in `Tus-*` headers"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
)]
pub(crate) async fn options_uploads() -> ApiResult<Response> {
    Err(ApiError::not_implemented("uploads.options"))
}

/// Start an upload (`Upload-Length`, `Upload-Metadata` with `parentId` and `name`, or
/// `fileId`). Answers 201 with `Location`.
#[utoipa::path(
    post,
    path = "/v1/uploads",
    tag = "uploads",
    operation_id = "createUpload",
    responses(
        (status = 201, description = "Created; `Location` names the upload"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn create_upload(_caller: RequireScope<Write>) -> ApiResult<Response> {
    Err(ApiError::not_implemented("uploads.create"))
}

/// The stored offset (`Upload-Offset`), to resume after an interruption.
#[utoipa::path(
    head,
    path = "/v1/uploads/{uploadId}",
    tag = "uploads",
    operation_id = "uploadOffset",
    params(("uploadId" = Uuid, Path)),
    responses(
        (status = 200, description = "`Upload-Offset` and `Upload-Length` headers"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn upload_offset(
    _caller: RequireScope<Write>,
    ApiPath(_id): ApiPath<Uuid>,
) -> ApiResult<Response> {
    Err(ApiError::not_implemented("uploads.head"))
}

/// Append a chunk at `Upload-Offset` (409 `offset_mismatch` if it differs). The final chunk
/// commits the file and returns `Rustdrive-File-Id`.
#[utoipa::path(
    patch,
    path = "/v1/uploads/{uploadId}",
    tag = "uploads",
    operation_id = "appendChunk",
    params(("uploadId" = Uuid, Path)),
    request_body(content = Binary, content_type = "application/offset+octet-stream"),
    responses(
        (status = 204, description = "Stored; the new `Upload-Offset` is in the headers"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn append_chunk(
    _caller: RequireScope<Write>,
    ApiPath(_id): ApiPath<Uuid>,
    _body: Body,
) -> ApiResult<Response> {
    Err(ApiError::not_implemented("uploads.patch"))
}

/// Abort an upload and discard what was staged.
#[utoipa::path(
    delete,
    path = "/v1/uploads/{uploadId}",
    tag = "uploads",
    operation_id = "terminateUpload",
    params(("uploadId" = Uuid, Path)),
    responses(
        (status = 204, description = "Terminated"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn terminate_upload(
    _caller: RequireScope<Write>,
    ApiPath(_id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    Err(ApiError::not_implemented("uploads.delete"))
}
