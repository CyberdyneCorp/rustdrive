//! The tools: one module per tool, each a small adapter (decision D-4b.1) that parses its
//! input, calls the application's use case with the caller's `RequestContext` and maps the
//! result to a structured tool result.
//!
//! [`call`] runs a tool the [gate](crate::gate) admitted. A failed use case is a tool error
//! carrying the error's code and detail ([`app_error`]), so the agent reads why: `not_found`
//! for anything it cannot read, `forbidden` for what it reads but may not do, `unavailable`
//! (retryable) when authorization cannot be decided, never a silent allow or denial.

mod get_changes;
mod get_metadata;
mod list_folder;
mod read_file;
mod search;

use rmcp::model::{CallToolResult, JsonObject};
use rustdrive_application::usecases::tree::NodeView;
use rustdrive_application::{AppError, ErrorCode, RequestContext};
use rustdrive_domain::{Node, NodeKind, Timestamp};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::McpState;
use crate::catalog::ToolSpec;

pub(crate) use list_folder::folder_page;
pub(crate) use read_file::{TextChunk, read_text};

/// What a tool call answers: its structured result, or the tool error to show the agent.
pub(crate) type ToolResult = Result<Value, CallToolResult>;

/// Runs the tool `spec` with `arguments` for the caller `ctx`.
pub async fn call(
    state: &McpState,
    ctx: &RequestContext,
    spec: &ToolSpec,
    arguments: JsonObject,
) -> CallToolResult {
    dispatch(state, ctx, spec, arguments)
        .await
        .map_or_else(|error| error, CallToolResult::structured)
}

async fn dispatch(
    state: &McpState,
    ctx: &RequestContext,
    spec: &ToolSpec,
    arguments: JsonObject,
) -> ToolResult {
    match spec.name {
        "search_files" => search::run(state, ctx, parse(arguments)?).await,
        "list_folder" => list_folder::run(state, ctx, parse(arguments)?).await,
        "read_file" => read_file::run(state, ctx, parse(arguments)?).await,
        "get_metadata" => get_metadata::run(state, ctx, parse(arguments)?).await,
        "get_changes" => get_changes::run(state, ctx, parse(arguments)?).await,
        _ => Err(not_implemented(spec)),
    }
}

/// The tool's input; a tool error naming the problem when the arguments do not fit its type.
fn parse<T: DeserializeOwned>(arguments: JsonObject) -> Result<T, CallToolResult> {
    serde_json::from_value(Value::Object(arguments)).map_err(|e| {
        error_result(
            ErrorCode::InvalidRequest,
            &format!("invalid arguments: {e}"),
        )
    })
}

/// The tool error of a tool no stream has implemented yet.
fn not_implemented(spec: &ToolSpec) -> CallToolResult {
    error_result(
        ErrorCode::NotImplemented,
        &format!("`{}` is not implemented yet", spec.name),
    )
}

/// A tool error with a code and a detail the agent can read.
pub(crate) fn error_result(code: ErrorCode, detail: &str) -> CallToolResult {
    CallToolResult::structured_error(json!({ "code": code.as_str(), "detail": detail }))
}

/// The tool error of a failed use case. Internal details stay in the log; a retryable failure
/// (an undetermined authorization answer, a dependency down) says when to retry.
pub(crate) fn app_error(err: &AppError) -> CallToolResult {
    let code = err.code();
    if code == ErrorCode::Internal {
        tracing::error!(error = %err, "mcp tool failed");
        return error_result(code, "internal error");
    }
    let mut body = json!({ "code": code.as_str(), "detail": err.detail() });
    if let Some(after) = err.retry_after() {
        body["retryAfterSeconds"] = json!(after.as_secs().max(1));
    }
    CallToolResult::structured_error(body)
}

/// `Ok` of a serializable value.
pub(crate) fn to_value(value: &impl Serialize) -> ToolResult {
    serde_json::to_value(value).map_err(|e| app_error(&AppError::internal(e.to_string())))
}

/// A file or folder as the tools describe it: no content, no internal state.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NodeSummary {
    pub id: Uuid,
    pub name: String,
    /// `file`, `folder` or `shortcut`.
    pub kind: &'static str,
    pub drive_id: Uuid,
    pub parent_id: Option<Uuid>,
    pub mime_type: Option<String>,
    pub size: u64,
    pub trashed: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: Timestamp,
    #[serde(with = "time::serde::rfc3339")]
    pub modified_at: Timestamp,
}

impl NodeSummary {
    pub fn of(node: &Node) -> Self {
        let kind = match node.kind {
            NodeKind::Folder => "folder",
            NodeKind::File => "file",
            NodeKind::Shortcut { .. } => "shortcut",
        };
        Self {
            id: node.id.as_uuid(),
            name: node.name.to_string(),
            kind,
            drive_id: node.drive.as_uuid(),
            parent_id: node.parent.map(|p| p.as_uuid()),
            mime_type: node.mime_type.clone(),
            size: node.size,
            trashed: node.is_trashed(),
            created_at: node.created_at,
            modified_at: node.updated_at,
        }
    }

    pub fn of_views(views: &[NodeView]) -> Vec<Self> {
        views.iter().map(|v| Self::of(&v.node)).collect()
    }
}

/// A result's text content.
#[cfg(test)]
fn text_of(result: &CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|c| c.as_text().map(|t| t.text.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn internal_detail_stays_in_the_log() {
        let result = app_error(&AppError::internal("database password is hunter2"));
        assert_eq!(result.is_error, Some(true));
        let text = text_of(&result);
        assert!(!text.contains("hunter2"), "{text}");
        assert!(text.contains("internal"), "{text}");
    }

    #[test]
    fn an_undetermined_answer_is_retryable_never_a_denial() {
        let err = AppError::unavailable("graph down").with_retry_after(Duration::from_secs(2));
        let result = app_error(&err);
        let body = result.structured_content.unwrap_or_default();
        assert_eq!(body["code"], "unavailable");
        assert_eq!(body["retryAfterSeconds"], 2);
    }

    #[test]
    fn arguments_of_the_wrong_shape_are_a_tool_error() {
        let parsed = parse::<crate::inputs::ReadFileInput>(JsonObject::new());
        let result = parsed.err().map(|r| text_of(&r)).unwrap_or_default();
        assert!(result.contains("invalid_request"), "{result}");
    }
}
