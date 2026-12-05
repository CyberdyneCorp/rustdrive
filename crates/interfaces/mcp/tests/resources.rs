//! The `rustdrive://file|folder` resources (task 2.6) through rmcp's client on the in-process
//! router: their templates, a readable file's metadata and first text chunk, a folder's first
//! page, and the not-found of an unreadable node, which names nothing.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod read_support;

use read_support::{Client, Harness};
use rmcp::ServiceError;
use rmcp::model::{ErrorCode, ReadResourceRequestParams, ReadResourceResult, ResourceContents};
use rustdrive_domain::Scope;
use serde_json::Value;
use uuid::Uuid;

const READ: &[Scope] = &[Scope::Read];

async fn read(client: &Client, uri: String) -> Result<ReadResourceResult, ServiceError> {
    client
        .0
        .read_resource(ReadResourceRequestParams::new(uri))
        .await
}

/// Each content's text and MIME type.
fn parts(result: &ReadResourceResult) -> Vec<(String, Option<String>)> {
    result
        .contents
        .iter()
        .map(|c| match c {
            ResourceContents::TextResourceContents {
                text, mime_type, ..
            } => (text.clone(), mime_type.clone()),
            other => panic!("only text contents: {other:?}"),
        })
        .collect()
}

fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

#[tokio::test]
async fn the_templates_name_files_and_folders() {
    let h = Harness::start().await;
    let client = h.client("alice", READ).await;
    let templates = client.0.list_all_resource_templates().await.unwrap();
    let uris: Vec<_> = templates.iter().map(|t| t.uri_template.as_str()).collect();
    assert_eq!(uris, ["rustdrive://file/{id}", "rustdrive://folder/{id}"]);
}

#[tokio::test]
async fn a_file_resource_holds_its_metadata_and_first_text_chunk() {
    let h = Harness::start().await;
    let (_, root) = h.world.personal_drive("alice").await;
    let file = h
        .upload(
            "alice",
            root.id,
            "todo.txt",
            "text/plain",
            b"buy milk, then write the docs",
        )
        .await;
    let alice = h.client("alice", READ).await;
    let result = read(&alice, format!("rustdrive://file/{}", file.id))
        .await
        .unwrap();
    let parts = parts(&result);
    assert_eq!(parts.len(), 2);
    let meta = json(&parts[0].0);
    assert_eq!(parts[0].1.as_deref(), Some("application/json"));
    assert_eq!(meta["file"]["name"], "todo.txt");
    assert_eq!(meta["contentIncluded"], true);
    assert_eq!(meta["nextOffset"], 16, "the first chunk only");
    assert_eq!(
        parts[1],
        ("buy milk, then w".to_owned(), Some("text/plain".to_owned()))
    );
}

#[tokio::test]
async fn a_binary_file_resource_holds_its_metadata_only() {
    let h = Harness::start().await;
    let (_, root) = h.world.personal_drive("alice").await;
    let file = h
        .upload("alice", root.id, "logo.png", "image/png", b"\x89PNG")
        .await;
    let alice = h.client("alice", READ).await;
    let result = read(&alice, format!("rustdrive://file/{}", file.id))
        .await
        .unwrap();
    let parts = parts(&result);
    assert_eq!(parts.len(), 1);
    let meta = json(&parts[0].0);
    assert_eq!(meta["contentIncluded"], false);
    assert_eq!(meta["file"]["mimeType"], "image/png");
}

#[tokio::test]
async fn a_folder_resource_holds_its_first_page_of_children() {
    let h = Harness::start().await;
    let (_, root) = h.world.personal_drive("alice").await;
    h.upload("alice", root.id, "a.txt", "text/plain", b"a")
        .await;
    let alice = h.client("alice", READ).await;
    let result = read(&alice, format!("rustdrive://folder/{}", root.id))
        .await
        .unwrap();
    let page = json(&parts(&result)[0].0);
    assert_eq!(page["folderId"], root.id.to_string());
    assert_eq!(page["children"][0]["name"], "a.txt");
}

fn rpc_error(result: Result<ReadResourceResult, ServiceError>) -> rmcp::ErrorData {
    match result {
        Err(ServiceError::McpError(error)) => error,
        other => panic!("expected a protocol error: {other:?}"),
    }
}

/// MCP spec, "Unreadable resource": not found, and the file's name is not revealed.
#[tokio::test]
async fn an_unreadable_resource_is_not_found_without_its_name() {
    let h = Harness::start().await;
    let (_, root) = h.world.personal_drive("alice").await;
    h.world.personal_drive("bob").await;
    let file = h
        .upload("alice", root.id, "acquisition-plan.txt", "text/plain", b"s")
        .await;
    let bob = h.client("bob", READ).await;
    for uri in [
        format!("rustdrive://file/{}", file.id),
        format!("rustdrive://folder/{}", root.id),
    ] {
        let error = rpc_error(read(&bob, uri).await);
        assert_eq!(error.code, ErrorCode::RESOURCE_NOT_FOUND);
        let shown = format!("{error:?}");
        assert!(!shown.contains("acquisition"), "{shown}");
        assert!(!shown.contains("My Drive"), "{shown}");
    }
    let missing = rpc_error(read(&bob, format!("rustdrive://file/{}", Uuid::nil())).await);
    assert_eq!(
        missing.message, "resource not found",
        "unreadable and missing look alike"
    );
}
