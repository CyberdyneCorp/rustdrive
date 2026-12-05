//! `create_file_request`: an upload-only link into a folder, through the use case of
//! `POST /v1/folders/{folderId}/requests`. It needs `write` on the folder. Uploads through it are
//! quarantined and scanned like any file-request upload; the agent sets no limits, so the
//! server's defaults apply.

use rustdrive_application::RequestContext;
use rustdrive_application::usecases::file_requests::{self as uc, NewFileRequest};
use rustdrive_domain::{NodeId, UploadLimits};
use serde_json::json;
use time::format_description::well_known::Rfc3339;

use super::{ToolResult, app_error, expiry, sharing_ctx};
use crate::McpState;
use crate::inputs::CreateFileRequestInput;

pub(super) async fn run(
    state: &McpState,
    ctx: &RequestContext,
    input: CreateFileRequestInput,
) -> ToolResult {
    let ctx = sharing_ctx(ctx)?;
    let cmd = NewFileRequest {
        folder: NodeId::from_uuid(input.folder_id),
        title: input.title,
        instructions: input.instructions,
        limits: UploadLimits::default(),
        require_sign_in: false,
        expires_at: expiry(state.services.clock.now(), input.expires_in_days)?,
    };
    let created = uc::create_request(&state.services, &ctx, cmd)
        .await
        .map_err(|e| app_error(&e))?;
    let request = created.request;
    Ok(json!({
        "requestId": request.id.as_uuid(),
        "folderId": request.folder.as_uuid(),
        "url": created.url,
        "title": request.title,
        "expiresAt": request.expires_at.and_then(|at| at.format(&Rfc3339).ok()),
    }))
}
