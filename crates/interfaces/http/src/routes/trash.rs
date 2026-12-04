//! Trash, restore and empty the trash (owned by W3-TREE).

use rustdrive_api_types::files::{File, FileList, TrashQuery};

use super::prelude::*;

/// Move a file or folder (with its subtree) to the trash.
#[utoipa::path(
    post,
    path = "/v1/files/{fileId}/trash",
    tag = "trash",
    operation_id = "trashFile",
    params(("fileId" = Uuid, Path)),
    responses(
        (status = 200, description = "The trashed file", body = File),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn trash_file(
    _caller: RequireScope<Write>,
    ApiPath(_id): ApiPath<Uuid>,
) -> ApiResult<Json<File>> {
    Err(ApiError::not_implemented("files.trash"))
}

/// Restore a trashed file or folder.
///
/// It returns to its original parent, or to the drive root when that parent is gone or
/// trashed; a taken name gets a ` (n)` suffix.
#[utoipa::path(
    post,
    path = "/v1/files/{fileId}/restore",
    tag = "trash",
    operation_id = "restoreFile",
    params(("fileId" = Uuid, Path)),
    responses(
        (status = 200, description = "The restored file", body = File),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn restore_file(
    _caller: RequireScope<Write>,
    ApiPath(_id): ApiPath<Uuid>,
) -> ApiResult<Json<File>> {
    Err(ApiError::not_implemented("files.restore"))
}

/// List what was trashed in a drive, newest first.
#[utoipa::path(
    get,
    path = "/v1/trash",
    tag = "trash",
    operation_id = "listTrash",
    params(TrashQuery),
    responses(
        (status = 200, description = "One page of trashed items", body = FileList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn list_trash(
    _caller: RequireScope<Read>,
    ApiQuery(_query): ApiQuery<TrashQuery>,
) -> ApiResult<Json<FileList>> {
    Err(ApiError::not_implemented("trash.list"))
}

/// Permanently delete everything in a drive's trash (manage access only).
#[utoipa::path(
    delete,
    path = "/v1/trash",
    tag = "trash",
    operation_id = "emptyTrash",
    params(TrashQuery),
    responses(
        (status = 204, description = "Emptied"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn empty_trash(
    _caller: RequireScope<Write>,
    ApiQuery(_query): ApiQuery<TrashQuery>,
) -> ApiResult<StatusCode> {
    Err(ApiError::not_implemented("trash.empty"))
}
