//! `get_metadata`: a node's metadata documents by namespace, through phase 3's metadata use
//! cases. With `namespace`, that document only (`not_found` when the node has none).

use rustdrive_application::RequestContext;
use rustdrive_application::usecases::metadata::{get_metadata, list_metadata};
use rustdrive_domain::{MetadataEntry, NodeId};
use serde_json::{Map, Value, json};

use super::{ToolResult, app_error};
use crate::McpState;
use crate::inputs::GetMetadataInput;

pub(super) async fn run(
    state: &McpState,
    ctx: &RequestContext,
    input: GetMetadataInput,
) -> ToolResult {
    let node = NodeId::from_uuid(input.node_id);
    let s = &state.services;
    let entries = match input.namespace.as_deref() {
        Some(namespace) => get_metadata(s, ctx, node, namespace).await.map(|e| vec![e]),
        None => list_metadata(s, ctx, node).await,
    }
    .map_err(|e| app_error(&e))?;
    Ok(json!({ "nodeId": input.node_id, "namespaces": by_namespace(entries) }))
}

/// The documents, keyed by namespace.
fn by_namespace(entries: Vec<MetadataEntry>) -> Map<String, Value> {
    entries
        .into_iter()
        .map(|e| {
            let doc = Value::Object(e.doc.as_map().clone());
            (e.namespace.to_string(), doc)
        })
        .collect()
}
