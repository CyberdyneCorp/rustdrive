//! `POST /v1/files` with a JSON body: create a folder or shortcut (owned by W3-TREE).
//! Reached through [`super::files_post`], which carries the OpenAPI annotation.

use axum::extract::State;
use rustdrive_api_types::files::{CreateFileRequest, CreateKind, File};
use rustdrive_application::AppError;
use rustdrive_application::usecases::tree::{self as uc, NodeView};
use rustdrive_domain::NodeId;

use super::files::tagged;
use super::prelude::*;
use crate::conventions::Tagged;
use crate::state::AppState;

pub(crate) async fn create_file(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiJson(request): ApiJson<CreateFileRequest>,
) -> ApiResult<(StatusCode, Tagged<Json<File>>)> {
    let kind = match (request.kind, request.shortcut_target_id) {
        (CreateKind::Folder, _) => uc::NewKind::Folder,
        (CreateKind::Shortcut, Some(target)) => uc::NewKind::Shortcut {
            target: NodeId::from_uuid(target),
        },
        (CreateKind::Shortcut, None) => {
            return Err(AppError::invalid("a shortcut needs shortcutTargetId").into());
        }
    };
    let cmd = uc::CreateNode {
        parent: NodeId::from_uuid(request.parent_id),
        name: request.name,
        kind,
        description: request.description,
    };
    let node = uc::create_node(&app.services, &ctx, cmd).await?;
    let view = NodeView {
        node,
        starred: false,
    };
    Ok((StatusCode::CREATED, tagged(&view)))
}
