//! The resources (task 2.6): `rustdrive://file/{id}` (the file's metadata, plus the first
//! chunk of its text within the `read_file` limits) and `rustdrive://folder/{id}` (the first
//! page of the folder's readable children).
//!
//! Reads go through the same use cases as the tools, so they need `rustdrive:read` and the
//! caller's read access to the node. A node the caller cannot read, like one that does not
//! exist, is a `resource_not_found` error whose message names nothing; an undetermined
//! authorization answer is an internal error saying to retry, never a not-found.

use rmcp::ErrorData;
use rmcp::model::{
    ErrorCode as RpcErrorCode, ReadResourceResult, ResourceContents, ResourceTemplate,
};
use rustdrive_application::usecases::{download, tree};
use rustdrive_application::{AppError, ErrorCode, RequestContext};
use rustdrive_domain::{NodeId, NodeKind};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::tools::{NodeSummary, TextChunk, folder_page, read_text};
use crate::{McpState, Routed};

/// The scheme and prefixes of the resource URIs.
pub const FILE_PREFIX: &str = "rustdrive://file/";
pub const FOLDER_PREFIX: &str = "rustdrive://folder/";

/// Children in a folder resource: the first page of `list_folder`.
const FOLDER_PAGE_SIZE: u16 = 100;

/// The two resource templates.
pub fn templates() -> Vec<ResourceTemplate> {
    vec![
        ResourceTemplate::new(format!("{FILE_PREFIX}{{id}}"), "file")
            .with_title("File")
            .with_description(
                "A file's metadata (JSON), plus the first chunk of its content when it is text.",
            ),
        ResourceTemplate::new(format!("{FOLDER_PREFIX}{{id}}"), "folder")
            .with_title("Folder")
            .with_description("The first page of a folder's children (JSON).")
            .with_mime_type(JSON),
    ]
}

const JSON: &str = "application/json";

/// What a resource URI names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    File(NodeId),
    Folder(NodeId),
}

fn parse(uri: &str) -> Option<Target> {
    let id = |rest: &str| Uuid::parse_str(rest).ok().map(NodeId::from_uuid);
    if let Some(rest) = uri.strip_prefix(FILE_PREFIX) {
        id(rest).map(Target::File)
    } else {
        uri.strip_prefix(FOLDER_PREFIX)
            .and_then(id)
            .map(Target::Folder)
    }
}

/// Reads the resource `uri` for `ctx`.
pub async fn read(
    state: &McpState,
    ctx: &RequestContext,
    uri: &str,
) -> Result<ReadResourceResult, ErrorData> {
    let state = &state.route(ctx).await.map_err(|e| rpc_error(&e))?;
    let contents = match parse(uri) {
        Some(Target::File(id)) => file(state, ctx, uri, id).await,
        Some(Target::Folder(id)) => folder(state, ctx, uri, id).await,
        None => Err(AppError::not_found()),
    }
    .map_err(|e| rpc_error(&e))?;
    Ok(ReadResourceResult::new(contents))
}

/// The file's metadata, then its first text chunk when it has text content.
async fn file(
    state: &Routed,
    ctx: &RequestContext,
    uri: &str,
    id: NodeId,
) -> Result<Vec<ResourceContents>, AppError> {
    let view = tree::get_node(&state.services, ctx, id).await?;
    if view.node.kind != NodeKind::File {
        return Err(AppError::invalid(format!(
            "not a file; read {FOLDER_PREFIX}{id} for a folder"
        )));
    }
    let chunk = first_chunk(state, ctx, &view.node).await?;
    let summary = json!({
        "file": NodeSummary::of(&view.node),
        "contentIncluded": chunk.is_some(),
        "nextOffset": chunk.as_ref().and_then(|c| c.next_offset),
    });
    let mut contents = vec![json_contents(uri, &summary)];
    if let Some(chunk) = chunk {
        let mime = view.node.mime_type.as_deref().unwrap_or("text/plain");
        contents.push(ResourceContents::text(chunk.text, uri).with_mime_type(mime));
    }
    Ok(contents)
}

/// The first chunk of a text file within the `read_file` limits; `None` for binary or empty
/// files and files above `mcp.read_max_file_bytes`.
async fn first_chunk(
    state: &Routed,
    ctx: &RequestContext,
    node: &rustdrive_domain::Node,
) -> Result<Option<TextChunk>, AppError> {
    let settings = &state.settings;
    if node.current_version.is_none() || node.size > settings.read_max_file_bytes {
        return Ok(None);
    }
    let s = &state.services;
    let content = download::locate(s, ctx, node.id, None).await?;
    read_text(s, &content, 0, settings.read_chunk_bytes).await
}

async fn folder(
    state: &Routed,
    ctx: &RequestContext,
    uri: &str,
    id: NodeId,
) -> Result<Vec<ResourceContents>, AppError> {
    let page = folder_page(state, ctx, id, FOLDER_PAGE_SIZE, None).await?;
    let value = serde_json::to_value(&page).map_err(|e| AppError::internal(e.to_string()))?;
    Ok(vec![json_contents(uri, &value)])
}

fn json_contents(uri: &str, value: &Value) -> ResourceContents {
    ResourceContents::text(value.to_string(), uri).with_mime_type(JSON)
}

/// The protocol error of a failed read. Not-found names nothing, so an unreadable node and a
/// missing one look alike.
fn rpc_error(err: &AppError) -> ErrorData {
    let code = err.code().client_facing();
    let data = Some(json!({ "code": code.as_str() }));
    match code {
        ErrorCode::NotFound => ErrorData::resource_not_found("resource not found", None),
        ErrorCode::Internal => {
            tracing::error!(error = %err, "mcp resource read failed");
            ErrorData::internal_error("internal error", data)
        }
        code if code.is_unavailable() => ErrorData::new(
            RpcErrorCode::INTERNAL_ERROR,
            format!("temporarily unavailable, retry: {}", err.detail()),
            data,
        ),
        _ => ErrorData::invalid_params(err.detail().to_owned(), data),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris_name_a_file_or_a_folder_by_id() {
        let id = Uuid::from_u128(7);
        let node = NodeId::from_uuid(id);
        assert_eq!(
            parse(&format!("{FILE_PREFIX}{id}")),
            Some(Target::File(node))
        );
        assert_eq!(
            parse(&format!("{FOLDER_PREFIX}{id}")),
            Some(Target::Folder(node))
        );
        assert_eq!(parse("rustdrive://file/not-a-uuid"), None);
        assert_eq!(parse(&format!("file:///{id}")), None);
    }

    #[test]
    fn not_found_names_nothing_and_unavailable_is_never_not_found() {
        let err = rpc_error(&AppError::not_found());
        assert_eq!(err.code, RpcErrorCode::RESOURCE_NOT_FOUND);
        assert_eq!(err.message, "resource not found");
        let err = rpc_error(&AppError::unavailable("graph down"));
        assert_eq!(err.code, RpcErrorCode::INTERNAL_ERROR);
    }

    #[test]
    fn shard_errors_are_retryable_and_never_name_the_internal_code() {
        for (err, wire) in [
            (AppError::tenant_moving(), "tenant_moving"),
            (AppError::shard_unavailable(), "shard_unavailable"),
            (AppError::tenant_not_here(), "shard_unavailable"),
        ] {
            let rpc = rpc_error(&err);
            assert_eq!(rpc.code, RpcErrorCode::INTERNAL_ERROR);
            assert!(rpc.message.contains("retry"), "{}", rpc.message);
            assert_eq!(rpc.data, Some(json!({ "code": wire })));
        }
    }

    #[test]
    fn templates_cover_files_and_folders() {
        let uris: Vec<_> = templates().into_iter().map(|t| t.uri_template).collect();
        assert_eq!(uris, ["rustdrive://file/{id}", "rustdrive://folder/{id}"]);
    }
}
