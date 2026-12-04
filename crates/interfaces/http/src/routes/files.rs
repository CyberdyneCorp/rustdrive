//! Get, list, update, copy and permanently delete files and folders (owned by W3-TREE).

use rustdrive_api_types::files::{
    CopyFileRequest, File, FileList, GetFileQuery, ListFilesQuery, UpdateFileRequest,
};

use super::prelude::*;

/// List a folder's children.
///
/// Folders first by default, then by `orderBy`; trashed children only with `trashed=true`.
#[utoipa::path(
    get,
    path = "/v1/files",
    tag = "files",
    operation_id = "listFiles",
    params(ListFilesQuery),
    responses(
        (status = 200, description = "One page of children", body = FileList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn list_files(
    _caller: RequireScope<Read>,
    ApiQuery(_query): ApiQuery<ListFilesQuery>,
) -> ApiResult<Json<FileList>> {
    Err(ApiError::not_implemented("files.list"))
}

/// Get a file's or folder's metadata.
#[utoipa::path(
    get,
    path = "/v1/files/{fileId}",
    tag = "files",
    operation_id = "getFile",
    params(("fileId" = Uuid, Path), GetFileQuery),
    responses(
        (status = 200, description = "The file", body = File),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn get_file(
    _caller: RequireScope<Read>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiQuery(_query): ApiQuery<GetFileQuery>,
) -> ApiResult<Json<File>> {
    Err(ApiError::not_implemented("files.get"))
}

/// Rename, move, star, describe, or mark a folder confidential.
///
/// Honors `If-Match`. Moving checks for cycles and the nesting limit; marking confidential
/// needs manage access.
#[utoipa::path(
    patch,
    path = "/v1/files/{fileId}",
    tag = "files",
    operation_id = "updateFile",
    params(("fileId" = Uuid, Path)),
    request_body = UpdateFileRequest,
    responses(
        (status = 200, description = "The updated file", body = File),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn update_file(
    _caller: RequireScope<Write>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiJson(_request): ApiJson<UpdateFileRequest>,
) -> ApiResult<Json<File>> {
    Err(ApiError::not_implemented("files.update"))
}

/// Permanently delete a file or folder and its subtree (manage access only).
#[utoipa::path(
    delete,
    path = "/v1/files/{fileId}",
    tag = "files",
    operation_id = "deleteFile",
    params(("fileId" = Uuid, Path)),
    responses(
        (status = 204, description = "Deleted"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn delete_file(
    _caller: RequireScope<Write>,
    ApiPath(_id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    Err(ApiError::not_implemented("files.delete"))
}

/// Copy a file or folder subtree. Content is shared by reference: no bytes are copied.
#[utoipa::path(
    post,
    path = "/v1/files/{fileId}/copy",
    tag = "files",
    operation_id = "copyFile",
    params(("fileId" = Uuid, Path)),
    request_body = CopyFileRequest,
    responses(
        (status = 201, description = "The copy", body = File),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn copy_file(
    _caller: RequireScope<Write>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiJson(_request): ApiJson<CopyFileRequest>,
) -> ApiResult<(StatusCode, Json<File>)> {
    Err(ApiError::not_implemented("files.copy"))
}
