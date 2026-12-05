//! File-request management (owned by W3-REQUESTS). Creating needs `write` on the folder;
//! listing, changing, closing and deleting need to be the creator or hold `manage` on it.
//! The rules live in `rustdrive_application::usecases::file_requests`.

use axum::extract::State;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::file_requests::{
    CreateFileRequestRequest, CreatedFileRequest, FileRequest, FileRequestList,
    UpdateFileRequestRequest,
};
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::usecases::file_requests::{
    self as uc, CreatedRequest, NewFileRequest, RequestChanges,
};
use rustdrive_domain::{self as domain, FileRequestId, NodeId, UploadLimits};

use super::prelude::*;
use crate::conventions::{PageTokens, QueryBinding};
use crate::state::AppState;

/// Items per page when the client does not say.
const DEFAULT_PAGE_SIZE: u16 = 100;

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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    tokens: PageTokens,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<PageQuery>,
) -> ApiResult<Json<FileRequestList>> {
    let binding = QueryBinding::new("folders.requests.list").param("folderId", &id.to_string());
    let now = app.services.clock.now();
    let limit = query.page_size.unwrap_or(DEFAULT_PAGE_SIZE);
    let page = match tokens.verify_opt(ctx.tenant, &binding, query.page_token.as_deref(), now)? {
        Some(cursor) => PageRequest::after(cursor, limit),
        None => PageRequest::first(limit),
    };
    let found = uc::list_requests(&app.services, &ctx, NodeId::from_uuid(id), &page).await?;
    Ok(Json(FileRequestList {
        next_page_token: found
            .next
            .map(|c| tokens.sign(ctx.tenant, &binding, &c, now))
            .transpose()?,
        requests: found.items.into_iter().map(request_dto).collect(),
    }))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(body): ApiJson<CreateFileRequestRequest>,
) -> ApiResult<(StatusCode, Json<CreatedFileRequest>)> {
    let cmd = NewFileRequest {
        folder: NodeId::from_uuid(id),
        title: body.title,
        instructions: body.instructions,
        limits: UploadLimits {
            max_file_bytes: body.max_file_bytes,
            max_files: body.max_files,
            max_total_bytes: body.max_total_bytes,
            allowed_mime_types: body.allowed_mime_types,
        },
        require_sign_in: body.require_sign_in,
        expires_at: body.expires_at,
    };
    let CreatedRequest {
        request,
        url,
        token,
    } = uc::create_request(&app.services, &ctx, cmd).await?;
    let created = CreatedFileRequest {
        request: request_dto(request),
        url,
        token,
    };
    Ok((StatusCode::CREATED, Json(created)))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(body): ApiJson<UpdateFileRequestRequest>,
) -> ApiResult<Json<FileRequest>> {
    let changes = RequestChanges {
        title: body.title,
        instructions: body.instructions,
        max_file_bytes: body.max_file_bytes,
        max_files: body.max_files,
        max_total_bytes: body.max_total_bytes,
        allowed_mime_types: body.allowed_mime_types,
        require_sign_in: body.require_sign_in,
        expires_at: body.expires_at,
        closed: body.closed,
    };
    let id = FileRequestId::from_uuid(id);
    let request = uc::update_request(&app.services, &ctx, id, changes).await?;
    Ok(Json(request_dto(request)))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    uc::delete_request(&app.services, &ctx, FileRequestId::from_uuid(id)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// A request as its managers see it; never its token.
fn request_dto(request: domain::FileRequest) -> FileRequest {
    let limits = request.limits;
    FileRequest {
        id: request.id.as_uuid(),
        folder_id: request.folder.as_uuid(),
        title: request.title,
        instructions: request.instructions,
        max_file_bytes: limits.max_file_bytes,
        max_files: limits.max_files,
        max_total_bytes: limits.max_total_bytes,
        allowed_mime_types: limits.allowed_mime_types,
        require_sign_in: request.require_sign_in,
        expires_at: request.expires_at,
        closed_at: request.closed_at,
        upload_count: request.uploads,
        total_bytes: request.bytes,
        created_by: request.created_by.as_str().to_owned(),
        created_at: request.created_at,
    }
}
