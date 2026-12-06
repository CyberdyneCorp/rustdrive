//! The scope gate (task 2.2, decisions C4 and C5) and the tool annotations (task 2.6), through
//! rmcp's client on the in-process router: the tool list follows the token's scopes, a call
//! outside them runs nothing and is recorded as the audited `mcp.tool_denied`, and the list
//! carries the hints.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod read_support;

use read_support::Harness;
use rustdrive_domain::{EventKind, FeedVisibility, Scope};
use serde_json::json;

const READ_TOOLS: [&str; 5] = [
    "search_files",
    "list_folder",
    "read_file",
    "get_metadata",
    "get_changes",
];
const WRITE_TOOLS: [&str; 4] = ["upload_file", "move", "set_metadata", "annotate"];
const SHARE_TOOLS: [&str; 3] = ["share", "create_share_link", "create_file_request"];

/// MCP spec, "Read-only token sees read tools only".
#[tokio::test]
async fn a_read_only_token_lists_exactly_the_five_read_tools() {
    let h = Harness::start().await;
    let client = h.client("alice", &[Scope::Read]).await;
    assert_eq!(client.tool_names().await, READ_TOOLS);
}

#[tokio::test]
async fn each_scope_adds_its_tools() {
    let h = Harness::start().await;
    let write = h.client("alice", &[Scope::Read, Scope::Write]).await;
    let expected: Vec<&str> = READ_TOOLS.iter().chain(&WRITE_TOOLS).copied().collect();
    assert_eq!(write.tool_names().await, expected);

    let share = h.client("alice", &[Scope::Share]).await;
    assert_eq!(share.tool_names().await, SHARE_TOOLS);

    let none = h.client("alice", &[Scope::Admin]).await;
    assert!(none.tool_names().await.is_empty(), "admin is no tool scope");
}

/// MCP spec, "Out-of-scope tool call": an insufficient-scope error, nothing written, and an
/// audit entry recording the denial.
#[tokio::test]
async fn a_forced_upload_with_a_read_only_token_is_denied_and_audited() {
    let h = Harness::start().await;
    let (_, root) = h.world.personal_drive("alice").await;
    let nodes_before = h.world.uow.state().await.tree.nodes.len();
    let client = h.client("alice", &[Scope::Read]).await;
    let args = json!({"parentId": root.id.as_uuid(), "name": "x.txt", "content": "hi"});
    let error = client.tool_error("upload_file", args).await;
    assert_eq!(error["code"], "insufficient_scope");
    assert!(
        error["detail"]
            .as_str()
            .unwrap()
            .contains("rustdrive:write"),
        "{error}"
    );

    assert_eq!(h.world.uow.state().await.tree.nodes.len(), nodes_before);
    let denials = h.world.uow.events_of(EventKind::McpToolDenied).await;
    assert_eq!(denials.len(), 1);
    let denial = &denials[0];
    assert!(denial.audited, "mcp.tool_denied is always audited");
    assert_eq!(
        denial
            .actor
            .as_ref()
            .map(rustdrive_domain::SubjectId::as_str),
        Some("alice")
    );
    assert_eq!(denial.payload["tool"], "upload_file");
    assert_eq!(denial.payload["scope"], "rustdrive:write");
    assert_eq!(denial.payload["reason"], "insufficient_scope");
    let hidden = denial.kind.feed_visibility() == FeedVisibility::Hidden;
    assert!(hidden, "denials never reach the change feed");
}

/// The gate checks the call, not the arguments: an out-of-scope call with malformed arguments
/// is still a recorded denial, and an in-scope call records none.
#[tokio::test]
async fn the_gate_runs_before_the_arguments_and_admits_in_scope_calls() {
    let h = Harness::start().await;
    h.world.personal_drive("alice").await;
    let client = h.client("alice", &[Scope::Read]).await;
    let error = client.tool_error("create_share_link", json!({})).await;
    assert_eq!(error["code"], "insufficient_scope");
    client.ok("list_folder", json!({})).await;
    let denials = h.world.uow.events_of(EventKind::McpToolDenied).await;
    assert_eq!(denials.len(), 1);
    assert_eq!(denials[0].payload["scope"], "rustdrive:share");
}

/// MCP spec, "Annotations in the tool list" (task 2.6).
#[tokio::test]
async fn the_tool_list_carries_the_hints() {
    let h = Harness::start().await;
    let scopes = [Scope::Read, Scope::Write, Scope::Share];
    let client = h.client("alice", &scopes).await;
    let tools = client.0.list_all_tools().await.unwrap();
    let hints = |name: &str| {
        let tool = tools.iter().find(|t| t.name == name).unwrap();
        tool.annotations.clone().unwrap()
    };
    for name in SHARE_TOOLS {
        assert_eq!(hints(name).destructive_hint, Some(true), "{name}");
        assert_eq!(hints(name).read_only_hint, Some(false), "{name}");
    }
    for name in READ_TOOLS {
        assert_eq!(hints(name).read_only_hint, Some(true), "{name}");
    }
    assert_eq!(hints("move").idempotent_hint, Some(false));
    assert_eq!(hints("list_folder").open_world_hint, Some(false));
}
