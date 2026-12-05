//! `annotate`: an anchored annotation on a file's current version, through the use case of
//! `POST /v1/files/{id}/annotations`. Annotating needs `comment` access on the file.

use rustdrive_application::RequestContext;
use rustdrive_application::usecases::annotations::{self as uc, CreateAnnotation};
use rustdrive_domain::NodeId;
use serde_json::{Value, json};

use super::{ToolResult, app_error};
use crate::McpState;
use crate::inputs::AnnotateInput;

pub(super) async fn run(
    state: &McpState,
    ctx: &RequestContext,
    input: AnnotateInput,
) -> ToolResult {
    let cmd = CreateAnnotation {
        file: NodeId::from_uuid(input.file_id),
        anchor: input.anchor,
        body: Value::Object(input.body),
    };
    let view = uc::create_annotation(&state.services, ctx, cmd)
        .await
        .map_err(|e| app_error(&e))?;
    let annotation = view.annotation;
    Ok(json!({
        "annotationId": annotation.id.as_uuid(),
        "fileId": annotation.node.as_uuid(),
        "versionId": annotation.version.as_uuid(),
    }))
}
