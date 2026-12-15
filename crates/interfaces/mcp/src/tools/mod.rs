//! The tools: one module per tool, each a small adapter (decision D-4b.1) that parses its
//! input, calls the application's use case with the caller's `RequestContext` and maps the
//! result to a structured tool result.
//!
//! [`call`] runs a tool the [gate](crate::gate) admitted. A failed use case is a tool error
//! carrying the error's code and detail ([`app_error`]), so the agent reads why: `not_found`
//! for anything it cannot read, `forbidden` for what it reads but may not do, `unavailable`
//! (retryable) when authorization cannot be decided, never a silent allow or denial.

mod annotate;
mod file_request;
mod get_changes;
mod get_metadata;
mod list_folder;
mod move_node;
mod read_file;
mod search;
mod set_metadata;
mod share;
mod share_link;
mod upload;

use rmcp::model::{CallToolResult, JsonObject};
use rustdrive_application::usecases::tree::NodeView;
use rustdrive_application::{AppError, ErrorCode, RequestContext};
use rustdrive_domain::{Node, NodeKind, Scope, Timestamp};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::Routed;
use crate::catalog::ToolSpec;

pub(crate) use list_folder::folder_page;
pub(crate) use read_file::{TextChunk, read_text};

/// What a tool call answers: its structured result, or the tool error to show the agent.
pub(crate) type ToolResult = Result<Value, CallToolResult>;

/// Runs the tool `spec` with `arguments` for the caller `ctx`.
pub async fn call(
    state: &Routed,
    ctx: &RequestContext,
    spec: &ToolSpec,
    arguments: JsonObject,
) -> CallToolResult {
    dispatch(state, ctx, spec, arguments)
        .await
        .map_or_else(|error| error, CallToolResult::structured)
}

async fn dispatch(
    state: &Routed,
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
        "upload_file" => upload::run(state, ctx, parse(arguments)?).await,
        "move" => move_node::run(state, ctx, parse(arguments)?).await,
        "set_metadata" => set_metadata::run(state, ctx, parse(arguments)?).await,
        "annotate" => annotate::run(state, ctx, parse(arguments)?).await,
        "share" => share::run(state, ctx, parse(arguments)?).await,
        "create_share_link" => share_link::run(state, ctx, parse(arguments)?).await,
        "create_file_request" => file_request::run(state, ctx, parse(arguments)?).await,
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
    rustdrive_application::quota::metrics::count_refusal("mcp", err);
    let code = err.code().client_facing();
    if code == ErrorCode::Internal {
        tracing::error!(error = %err, "mcp tool failed");
        return error_result(code, "internal error");
    }
    let mut body = json!({ "code": code.as_str(), "detail": err.detail() });
    if let Some(after) = err.retry_after() {
        body["retryAfterSeconds"] = json!(after.as_secs().max(1));
    }
    // A storage quota refusal carries the figures REST's problem carries; the detail names
    // the scope and the free bytes.
    if let Some(refusal) = err.quota_refusal() {
        body["scope"] = json!(refusal.scope.as_str());
        body["freeBytes"] = json!(refusal.free_bytes());
        body["limitBytes"] = json!(refusal.limit_bytes);
        body["usedBytes"] = json!(refusal.used_bytes);
        body["requiredBytes"] = json!(refusal.required_bytes);
    }
    CallToolResult::structured_error(body)
}

/// `Ok` of a serializable value.
pub(crate) fn to_value(value: &impl Serialize) -> ToolResult {
    serde_json::to_value(value).map_err(|e| app_error(&AppError::internal(e.to_string())))
}

/// The caller as the sharing use cases see it, for the sharing tools only.
///
/// Sharing tools need `rustdrive:share` (decision C4), while the sharing use cases, shared with
/// REST where sharing is a write, ask for `rustdrive:write`. A token with `rustdrive:share` is
/// therefore handed to them with `rustdrive:write` added; the context lives for that one call,
/// so no other tool gains anything. Without `rustdrive:share` the call is refused here, whether
/// or not the gate ran first. ReBAC still checks every node.
pub(crate) fn sharing_ctx(ctx: &RequestContext) -> Result<RequestContext, CallToolResult> {
    ctx.require_scope(Scope::Share)
        .map_err(|err| app_error(&err))?;
    let mut sharing = ctx.clone();
    sharing.scopes.insert(Scope::Write);
    Ok(sharing)
}

/// `days` from `now`; `None` without days. Zero days or more than the clock can count are
/// `invalid_request`.
pub(crate) fn expiry(
    now: Timestamp,
    days: Option<u32>,
) -> Result<Option<Timestamp>, CallToolResult> {
    let Some(days) = days else {
        return Ok(None);
    };
    let invalid = || {
        error_result(
            ErrorCode::InvalidRequest,
            "expiresInDays must be 1 or more days that fit the calendar",
        )
    };
    if days == 0 {
        return Err(invalid());
    }
    now.checked_add(time::Duration::days(i64::from(days)))
        .map(Some)
        .ok_or_else(invalid)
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
    fn shard_errors_are_retryable_and_never_name_the_internal_code() {
        for (err, wire) in [
            (AppError::tenant_moving(), "tenant_moving"),
            (AppError::shard_unavailable(), "shard_unavailable"),
            (AppError::tenant_not_here(), "shard_unavailable"),
        ] {
            let result = app_error(&err);
            assert_eq!(result.is_error, Some(true));
            assert!(!text_of(&result).contains("tenant_not_here"));
            let body = result.structured_content.unwrap_or_default();
            assert_eq!(body["code"], wire);
            assert!(body["retryAfterSeconds"].as_u64() >= Some(1), "{body}");
        }
    }

    #[test]
    fn a_quarantined_file_is_not_found() {
        let err = AppError::new(ErrorCode::Quarantined, "held for scanning");
        let body = app_error(&err).structured_content.unwrap_or_default();
        assert_eq!(body["code"], "not_found");
    }

    #[test]
    fn a_hook_rejection_is_a_tool_error_with_the_hooks_reason() {
        let result = app_error(&AppError::hook_rejected("missing invoice number"));
        assert_eq!(result.is_error, Some(true));
        let body = result.structured_content.unwrap_or_default();
        assert_eq!(body["code"], "hook_rejected");
        assert_eq!(body["detail"], "missing invoice number");
    }

    #[test]
    fn arguments_of_the_wrong_shape_are_a_tool_error() {
        let parsed = parse::<crate::inputs::ReadFileInput>(JsonObject::new());
        let result = parsed.err().map(|r| text_of(&r)).unwrap_or_default();
        assert!(result.contains("invalid_request"), "{result}");
    }

    fn caller(scopes: &[Scope]) -> RequestContext {
        RequestContext {
            install_permissions: std::collections::BTreeSet::new(),
            tenant: rustdrive_domain::TenantId::from_uuid(Uuid::from_u128(1)),
            subject: rustdrive_domain::SubjectId::new("agent"),
            roles: std::collections::BTreeSet::new(),
            permissions: std::collections::BTreeSet::new(),
            scopes: scopes.iter().copied().collect(),
            request_id: None,
        }
    }

    #[test]
    fn sharing_needs_the_share_scope_and_then_counts_as_a_write() {
        let refused = sharing_ctx(&caller(&[Scope::Read, Scope::Write])).err();
        let text = refused.map(|r| text_of(&r)).unwrap_or_default();
        assert!(text.contains("insufficient_scope"), "{text}");

        let sharing = sharing_ctx(&caller(&[Scope::Read, Scope::Share])).ok();
        let scopes = sharing.map(|c| c.scopes.into_iter().collect::<Vec<_>>());
        assert_eq!(scopes, Some(vec![Scope::Read, Scope::Write, Scope::Share]));
    }

    #[test]
    fn expiry_counts_whole_days_and_refuses_zero_or_overflow() {
        let now = Timestamp::UNIX_EPOCH;
        assert_eq!(expiry(now, None).ok(), Some(None));
        let week = expiry(now, Some(7)).ok().flatten();
        assert_eq!(week, Some(now + time::Duration::days(7)));
        assert!(expiry(now, Some(0)).is_err());
        assert!(expiry(now, Some(u32::MAX)).is_err());
    }
}
