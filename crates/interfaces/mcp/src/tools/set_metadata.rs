//! `set_metadata`: replace one namespace's document, through the use case of
//! `PUT /v1/files/{id}/metadata/{namespace}`. The agent writes as a person
//! (`MetadataWriter::User`, decision C6), so the domain refuses the namespaces of hooks
//! (`hook.*`), of Rustdrive (`system.*`) and of the S3 and WebDAV interfaces (`s3.*`, `dav.*`)
//! before anything is written.

use rustdrive_application::RequestContext;
use rustdrive_application::usecases::metadata::{self as uc, Change, WriteMetadata};
use rustdrive_domain::{MetadataWriter, NodeId};
use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;

use super::{ToolResult, app_error};
use crate::McpState;
use crate::inputs::SetMetadataInput;

pub(super) async fn run(
    state: &McpState,
    ctx: &RequestContext,
    input: SetMetadataInput,
) -> ToolResult {
    let cmd = WriteMetadata {
        node: NodeId::from_uuid(input.node_id),
        namespace: input.namespace,
        writer: MetadataWriter::User,
        change: Change::Replace(Value::Object(input.document)),
    };
    let entry = uc::write_metadata(&state.services, ctx, cmd, |_| Ok(()))
        .await
        .map_err(|e| app_error(&e))?;
    Ok(json!({
        "nodeId": entry.node.as_uuid(),
        "namespace": entry.namespace.as_str(),
        "document": entry.doc.into_value(),
        "schemaVersion": entry.schema_version,
        "updatedBy": entry.updated_by.as_str(),
        "updatedAt": entry.updated_at.format(&Rfc3339).ok(),
    }))
}
