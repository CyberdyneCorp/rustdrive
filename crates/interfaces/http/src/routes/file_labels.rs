//! Labels on files and folders (owned by W2-LABELS). Attaching and detaching need `write` on
//! the node; an unknown label is 404. Read them with `fields=labels` on the file.

use axum::extract::State;
use rustdrive_application::usecases::labels as uc;
use rustdrive_domain::{LabelId, NodeId};

use super::prelude::*;
use crate::state::AppState;

/// Attach a label from the catalog; attaching it again changes nothing.
#[utoipa::path(
    put,
    path = "/v1/files/{fileId}/labels/{labelId}",
    tag = "labels",
    operation_id = "attachLabel",
    params(("fileId" = Uuid, Path), ("labelId" = Uuid, Path)),
    responses(
        (status = 204, description = "Attached"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn attach_label(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath((file, label)): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    let (file, label) = (NodeId::from_uuid(file), LabelId::from_uuid(label));
    uc::attach_label(&app.services, &ctx, file, label).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Detach a label; detaching one the node does not carry changes nothing.
#[utoipa::path(
    delete,
    path = "/v1/files/{fileId}/labels/{labelId}",
    tag = "labels",
    operation_id = "detachLabel",
    params(("fileId" = Uuid, Path), ("labelId" = Uuid, Path)),
    responses(
        (status = 204, description = "Detached"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn detach_label(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath((file, label)): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    let (file, label) = (NodeId::from_uuid(file), LabelId::from_uuid(label));
    uc::detach_label(&app.services, &ctx, file, label).await?;
    Ok(StatusCode::NO_CONTENT)
}
