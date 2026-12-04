//! Trash, restore and empty the trash (owned by W3-TREE). The rules live in
//! `rustdrive_application::usecases::tree`; this file maps HTTP to them.

use axum::extract::State;
use rustdrive_api_types::files::{File, FileList, TrashQuery};
use rustdrive_application::usecases::tree as uc;
use rustdrive_domain::{DriveId, NodeId};

use super::files::{file_list, page_request, tagged};
use super::prelude::*;
use crate::conventions::{PageTokens, QueryBinding, Tagged};
use crate::state::AppState;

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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<Tagged<Json<File>>> {
    let view = uc::trash_node(&app.services, &ctx, NodeId::from_uuid(id)).await?;
    Ok(tagged(&view))
}

/// Restore a trashed file or folder.
///
/// It returns to its original parent, or to the drive root when that parent is gone or
/// trashed; a taken name gets a ` (n)` suffix. Items trashed together with a folder come back
/// by restoring that folder.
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<Tagged<Json<File>>> {
    let view = uc::restore_node(&app.services, &ctx, NodeId::from_uuid(id)).await?;
    Ok(tagged(&view))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    tokens: PageTokens,
    ApiQuery(query): ApiQuery<TrashQuery>,
) -> ApiResult<Json<FileList>> {
    let binding = QueryBinding::new("trash.list").param("driveId", &query.drive_id.to_string());
    let now = app.services.clock.now();
    let after = tokens.verify_opt(ctx.tenant, &binding, query.page_token.as_deref(), now)?;
    let page = page_request(after, query.page_size);
    let drive = DriveId::from_uuid(query.drive_id);
    let listed = uc::list_trash(&app.services, &ctx, drive, &page).await?;
    let list = file_list(listed, |cursor| {
        tokens.sign(ctx.tenant, &binding, cursor, now)
    })?;
    Ok(Json(list))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiQuery(query): ApiQuery<TrashQuery>,
) -> ApiResult<StatusCode> {
    uc::empty_trash(&app.services, &ctx, DriveId::from_uuid(query.drive_id)).await?;
    Ok(StatusCode::NO_CONTENT)
}
