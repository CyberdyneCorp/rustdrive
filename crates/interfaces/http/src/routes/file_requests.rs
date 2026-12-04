//! File-request management (owned by W3-REQUESTS). Creating needs `write` on the folder;
//! listing, changing, closing and deleting need to be the creator or hold `manage` on it.

use rustdrive_api_types::PageQuery;
use rustdrive_api_types::file_requests::{
    CreateFileRequestRequest, CreatedFileRequest, FileRequest, FileRequestList,
    UpdateFileRequestRequest,
};

use super::prelude::*;

/// List a folder's file requests, newest first.
#[utoipa::path(
    get,
    path = "/v1/folders/{folderId}/requests",
    tag = "requests",
    operation_id = "listFileRequests",
    params(("folderId" = Uuid, Path), PageQuery),
    responses(
        (status = 200, description = "One page of requests", body = FileRequestList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn list_file_requests(
    _caller: RequireScope<Read>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiQuery(_query): ApiQuery<PageQuery>,
) -> ApiResult<Json<FileRequestList>> {
    Err(ApiError::not_implemented("file_requests.list"))
}

/// Create an upload-only request on a folder. The answer carries the URL and token; nothing
/// returns them again.
#[utoipa::path(
    post,
    path = "/v1/folders/{folderId}/requests",
    tag = "requests",
    operation_id = "createFileRequest",
    params(("folderId" = Uuid, Path)),
    request_body = CreateFileRequestRequest,
    responses(
        (status = 201, description = "The request, its URL and token", body = CreatedFileRequest),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn create_file_request(
    _caller: RequireScope<Write>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiJson(_body): ApiJson<CreateFileRequestRequest>,
) -> ApiResult<(StatusCode, Json<CreatedFileRequest>)> {
    Err(ApiError::not_implemented("file_requests.create"))
}

/// Change a request's settings, or close it.
#[utoipa::path(
    patch,
    path = "/v1/requests/{requestId}",
    tag = "requests",
    operation_id = "updateFileRequest",
    params(("requestId" = Uuid, Path)),
    request_body = UpdateFileRequestRequest,
    responses(
        (status = 200, description = "The changed request", body = FileRequest),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn update_file_request(
    _caller: RequireScope<Write>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiJson(_body): ApiJson<UpdateFileRequestRequest>,
) -> ApiResult<Json<FileRequest>> {
    Err(ApiError::not_implemented("file_requests.update"))
}

/// Delete a request; files already uploaded stay in the folder.
#[utoipa::path(
    delete,
    path = "/v1/requests/{requestId}",
    tag = "requests",
    operation_id = "deleteFileRequest",
    params(("requestId" = Uuid, Path)),
    responses(
        (status = 204, description = "Deleted"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn delete_file_request(
    _caller: RequireScope<Write>,
    ApiPath(_id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    Err(ApiError::not_implemented("file_requests.delete"))
}
