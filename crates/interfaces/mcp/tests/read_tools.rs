//! The read tools (tasks 2.3 and 2.4) through rmcp's client on the in-process router over the
//! fakes: search and listing return only what the caller reads and page with a cursor,
//! metadata and the change feed follow the caller's access, and `read_file` reads text in
//! bounded chunks, refuses binary content and needs a range above the size limit.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod read_support;

use std::collections::BTreeSet;
use std::time::Duration;

use read_support::{CHUNK_BYTES, Client, Harness, MAX_FILE_BYTES};
use rustdrive_application::fakes::{FakeWorld, TestAuthz};
use rustdrive_application::usecases::metadata::{Change, WriteMetadata, write_metadata};
use rustdrive_application::usecases::tree::{CreateFolder, create_folder};
use rustdrive_domain::{MetadataWriter, Node, NodeId, Scope};
use serde_json::{Map, Value, json};

const READ: &[Scope] = &[Scope::Read];

fn names(list: &Value) -> Vec<String> {
    let items = list.as_array().unwrap();
    items
        .iter()
        .map(|f| f["name"].as_str().unwrap().to_owned())
        .collect()
}

async fn folder(h: &Harness, parent: NodeId, name: &str) -> Node {
    let cmd = CreateFolder {
        parent,
        name: name.to_owned(),
    };
    create_folder(&h.world.services, &h.world.ctx("alice"), cmd)
        .await
        .unwrap()
}

// --- search_files -------------------------------------------------------------------------

/// MCP spec, "Search respects authz".
#[tokio::test]
async fn search_hides_a_file_the_caller_cannot_read() {
    let h = Harness::start().await;
    let (_, root) = h.world.personal_drive("alice").await;
    h.world.personal_drive("bob").await;
    h.upload("alice", root.id, "report-2026.txt", "text/plain", b"q1")
        .await;
    let query = json!({"query": r#"name ~ "report""#});

    let bob = h.client("bob", READ).await;
    let page = bob.ok("search_files", query.clone()).await;
    assert_eq!(names(&page["files"]), [] as [&str; 0]);
    assert!(!page.contains_key("nextCursor"));

    let alice = h.client("alice", READ).await;
    let page = alice.ok("search_files", query).await;
    assert_eq!(names(&page["files"]), ["report-2026.txt"]);
}

#[tokio::test]
async fn search_pages_with_a_cursor_bound_to_its_query() {
    let h = Harness::start().await;
    let (_, root) = h.world.personal_drive("alice").await;
    for name in ["a.txt", "b.txt", "c.txt"] {
        h.world.clock.advance(Duration::from_secs(1));
        h.upload("alice", root.id, name, "text/plain", b"x").await;
    }
    let alice = h.client("alice", READ).await;
    let query = r#"name ~ ".txt""#;
    let first = alice
        .ok("search_files", json!({"query": query, "pageSize": 2}))
        .await;
    assert_eq!(names(&first["files"]), ["c.txt", "b.txt"], "newest first");
    let cursor = first["nextCursor"].clone();
    let args = json!({"query": query, "pageSize": 2, "cursor": cursor});
    let second = alice.ok("search_files", args).await;
    assert_eq!(names(&second["files"]), ["a.txt"]);
    assert!(!second.contains_key("nextCursor"));

    let other = json!({"query": r#"name ~ "a""#, "cursor": cursor});
    let error = alice.tool_error("search_files", other).await;
    assert_eq!(error["code"], "invalid_request", "{error}");
}

#[tokio::test]
async fn a_malformed_query_is_a_tool_error_with_its_reason() {
    let h = Harness::start().await;
    h.world.personal_drive("alice").await;
    let alice = h.client("alice", READ).await;
    let error = alice
        .tool_error("search_files", json!({"query": "name ~"}))
        .await;
    assert_eq!(error["code"], "invalid_query", "{error}");
}

/// An undetermined answer of the graph is a retryable tool error: never an empty result.
#[tokio::test]
async fn an_unavailable_graph_fails_the_search_never_hides() {
    let h = Harness::start_with(FakeWorld::with_authz(TestAuthz::Rebac)).await;
    let (_, root) = h.world.personal_drive("alice").await;
    h.upload("alice", root.id, "plan.txt", "text/plain", b"x")
        .await;
    h.world.graph.set_unavailable(true);
    let alice = h.client("alice", READ).await;
    let error = alice
        .tool_error("search_files", json!({"query": r#"name ~ "plan""#}))
        .await;
    assert_eq!(error["code"], "unavailable", "{error}");
}

// --- list_folder --------------------------------------------------------------------------

/// MCP spec, "Paged folder listing": 500 children, at most a page each call, a cursor to the
/// next page, and every child exactly once.
#[tokio::test]
async fn list_folder_pages_500_children_with_a_cursor() {
    let h = Harness::start().await;
    let (_, root) = h.world.personal_drive("alice").await;
    let big = folder(&h, root.id, "big").await;
    for i in 0..500 {
        folder(&h, big.id, &format!("child-{i:03}")).await;
    }
    let alice = h.client("alice", READ).await;
    let folder_id = big.id.as_uuid();
    let mut seen = BTreeSet::new();
    let mut cursor = Value::Null;
    let mut pages = 0;
    loop {
        let args = json!({"folderId": folder_id, "cursor": cursor});
        let page = alice.ok("list_folder", args).await;
        let children = names(&page["children"]);
        assert!(children.len() <= 100, "default page size");
        pages += 1;
        seen.extend(children);
        match page.get("nextCursor") {
            Some(next) => cursor = next.clone(),
            None => break,
        }
    }
    assert_eq!(seen.len(), 500);
    assert_eq!(pages, 5);
}

#[tokio::test]
async fn list_folder_defaults_to_the_personal_root_and_hides_unreadable_folders() {
    let h = Harness::start().await;
    let (_, root) = h.world.personal_drive("alice").await;
    h.world.personal_drive("bob").await;
    folder(&h, root.id, "docs").await;
    let alice = h.client("alice", READ).await;
    let page = alice.ok("list_folder", json!({"pageSize": 1000})).await;
    assert_eq!(page["folderId"], json!(root.id.as_uuid()));
    assert_eq!(names(&page["children"]), ["docs"]);

    let bob = h.client("bob", READ).await;
    let args = json!({"folderId": root.id.as_uuid()});
    let error = bob.tool_error("list_folder", args).await;
    assert_eq!(error["code"], "not_found");
}

// --- get_metadata -------------------------------------------------------------------------

async fn set_doc(h: &Harness, node: NodeId, namespace: &str, doc: Value) {
    let cmd = WriteMetadata {
        node,
        namespace: namespace.to_owned(),
        writer: MetadataWriter::User,
        change: Change::Replace(doc),
    };
    let any = |_: Option<&_>| Ok(());
    write_metadata(&h.world.services, &h.world.ctx("alice"), cmd, any)
        .await
        .unwrap();
}

#[tokio::test]
async fn get_metadata_returns_the_namespaces_of_a_readable_node() {
    let h = Harness::start().await;
    let (_, root) = h.world.personal_drive("alice").await;
    h.world.personal_drive("bob").await;
    let file = h
        .upload("alice", root.id, "c.pdf", "application/pdf", b"%PDF")
        .await;
    set_doc(&h, file.id, "legal.contract", json!({"status": "signed"})).await;
    set_doc(&h, file.id, "team.review", json!({"done": false})).await;
    let alice = h.client("alice", READ).await;
    let id = file.id.as_uuid();

    let all = alice.ok("get_metadata", json!({"nodeId": id})).await;
    let namespaces: Vec<&String> = all["namespaces"].as_object().unwrap().keys().collect();
    assert_eq!(namespaces, ["legal.contract", "team.review"]);
    let one = alice
        .ok(
            "get_metadata",
            json!({"nodeId": id, "namespace": "legal.contract"}),
        )
        .await;
    assert_eq!(
        one["namespaces"],
        json!({"legal.contract": {"status": "signed"}})
    );
    let missing = json!({"nodeId": id, "namespace": "other.ns"});
    assert_eq!(
        alice.tool_error("get_metadata", missing).await["code"],
        "not_found"
    );

    let bob = h.client("bob", READ).await;
    let error = bob.tool_error("get_metadata", json!({"nodeId": id})).await;
    assert_eq!(error["code"], "not_found");
}

// --- get_changes --------------------------------------------------------------------------

#[tokio::test]
async fn get_changes_polls_after_a_cursor_and_shows_only_readable_changes() {
    let h = Harness::start().await;
    let (_, root) = h.world.personal_drive("alice").await;
    h.world.personal_drive("bob").await;
    let alice = h.client("alice", READ).await;
    let bob = h.client("bob", READ).await;
    let start = alice.ok("get_changes", json!({})).await;
    assert_eq!(start["changes"], json!([]));
    assert_eq!(start["upToDate"], true);
    let bob_start = bob.ok("get_changes", json!({})).await;

    let file = h
        .upload("alice", root.id, "new.txt", "text/plain", b"x")
        .await;
    let page = alice
        .ok("get_changes", json!({"cursor": start["nextCursor"]}))
        .await;
    let changes = page["changes"].as_array().unwrap();
    assert!(
        changes
            .iter()
            .any(|c| c["kind"] == "file.created" && c["fileId"] == json!(file.id.as_uuid())),
        "{changes:?}"
    );
    let again = alice
        .ok("get_changes", json!({"cursor": page["nextCursor"]}))
        .await;
    assert_eq!(again["changes"], json!([]), "no duplicates");

    let bobs = bob
        .ok("get_changes", json!({"cursor": bob_start["nextCursor"]}))
        .await;
    assert_eq!(bobs["changes"], json!([]), "alice's drive is not bob's");
}

#[tokio::test]
async fn a_cursor_past_the_retention_window_is_expired() {
    let h = Harness::start().await;
    h.world.personal_drive("alice").await;
    let alice = h.client("alice", READ).await;
    let start = alice.ok("get_changes", json!({})).await;
    let retention = h.world.services.settings.event_retention;
    h.world.clock.advance(retention + Duration::from_secs(1));
    let error = alice
        .tool_error("get_changes", json!({"cursor": start["nextCursor"]}))
        .await;
    assert_eq!(error["code"], "cursor_expired", "{error}");
}

// --- read_file ----------------------------------------------------------------------------

async fn read(client: &Client, file: &Node, offset: Option<u64>) -> Map<String, Value> {
    let args = json!({"fileId": file.id.as_uuid(), "offset": offset});
    client.ok("read_file", args).await
}

/// MCP spec, "Chunked read": a file larger than a chunk and below the size limit is read one
/// chunk at a time, each with the next offset, until its end.
#[tokio::test]
async fn read_file_returns_chunks_with_the_next_offset() {
    let h = Harness::start().await;
    let (_, root) = h.world.personal_drive("alice").await;
    let content = "0123456789abcdefghijklmnopqrstuvwxyz-+";
    assert!(content.len() as u64 > 2 * CHUNK_BYTES);
    let file = h
        .upload(
            "alice",
            root.id,
            "notes.md",
            "text/markdown",
            content.as_bytes(),
        )
        .await;
    let alice = h.client("alice", READ).await;

    let first = read(&alice, &file, None).await;
    assert_eq!(first["text"], "0123456789abcdef");
    assert_eq!(first["nextOffset"], CHUNK_BYTES);
    assert_eq!(first["file"]["name"], "notes.md");
    let mut text = String::new();
    let mut offset = Some(0);
    while let Some(at) = offset {
        let chunk = read(&alice, &file, Some(at)).await;
        text.push_str(chunk["text"].as_str().unwrap());
        offset = chunk.get("nextOffset").map(|n| n.as_u64().unwrap());
    }
    assert_eq!(text, content);
}

#[tokio::test]
async fn a_chunk_ends_on_a_character_boundary() {
    let h = Harness::start().await;
    let (_, root) = h.world.personal_drive("alice").await;
    // 15 ASCII bytes, then 'é' across the 16-byte chunk limit.
    let content = "abcdefghijklmnoé!";
    let file = h
        .upload(
            "alice",
            root.id,
            "u.txt",
            "text/plain; charset=utf-8",
            content.as_bytes(),
        )
        .await;
    let alice = h.client("alice", READ).await;
    let first = read(&alice, &file, None).await;
    assert_eq!(first["text"], "abcdefghijklmno");
    assert_eq!(first["nextOffset"], 15);
    let rest = read(&alice, &file, Some(15)).await;
    assert_eq!(rest["text"], "é!");
    assert!(!rest.contains_key("nextOffset"));

    let inside = json!({"fileId": file.id.as_uuid(), "offset": 16});
    let error = alice.tool_error("read_file", inside).await;
    assert_eq!(error["code"], "invalid_request");
}

/// MCP spec, "Binary file": an error saying the content is binary, the metadata, no bytes.
#[tokio::test]
async fn binary_content_is_refused_with_its_metadata_only() {
    let h = Harness::start().await;
    let (_, root) = h.world.personal_drive("alice").await;
    let png = h
        .upload(
            "alice",
            root.id,
            "logo.png",
            "image/png",
            b"\x89PNG\r\n\x1a\n",
        )
        .await;
    let fake_text = h
        .upload("alice", root.id, "blob.txt", "text/plain", b"ok\xff\xfe\0")
        .await;
    let alice = h.client("alice", READ).await;
    for file in [&png, &fake_text] {
        let result = alice
            .call("read_file", json!({"fileId": file.id.as_uuid()}))
            .await;
        assert_eq!(result.is_error, Some(true));
        let error = result.structured_content.clone().unwrap();
        assert_eq!(error["code"], "unsupported_media_type");
        assert!(error["detail"].as_str().unwrap().contains("binary"));
        assert_eq!(error["file"]["name"], file.name.as_str());
        assert!(error.get("text").is_none());
        let shown = serde_json::to_string(&result.content).unwrap();
        assert!(
            !shown.contains("PNG") && !shown.contains("ok\\ufffd"),
            "{shown}"
        );
    }
}

#[tokio::test]
async fn a_file_above_the_size_limit_needs_an_explicit_range() {
    let h = Harness::start().await;
    let (_, root) = h.world.personal_drive("alice").await;
    let content = "x".repeat(usize::try_from(MAX_FILE_BYTES).unwrap() + 1);
    let file = h
        .upload(
            "alice",
            root.id,
            "big.log",
            "text/plain",
            content.as_bytes(),
        )
        .await;
    let alice = h.client("alice", READ).await;
    let id = file.id.as_uuid();
    let error = alice.tool_error("read_file", json!({"fileId": id})).await;
    assert_eq!(error["code"], "payload_too_large");
    assert_eq!(error["file"]["size"], MAX_FILE_BYTES + 1);

    let ranged = json!({"fileId": id, "offset": 10, "length": 1000});
    let chunk = alice.ok("read_file", ranged).await;
    assert_eq!(
        chunk["text"],
        "x".repeat(usize::try_from(CHUNK_BYTES).unwrap())
    );
    assert_eq!(chunk["nextOffset"], 10 + CHUNK_BYTES);
}

#[tokio::test]
async fn an_unreadable_file_is_not_found() {
    let h = Harness::start().await;
    let (_, root) = h.world.personal_drive("alice").await;
    h.world.personal_drive("bob").await;
    let file = h
        .upload("alice", root.id, "secret.txt", "text/plain", b"s")
        .await;
    let bob = h.client("bob", READ).await;
    let error = bob
        .tool_error("read_file", json!({"fileId": file.id.as_uuid()}))
        .await;
    assert_eq!(error["code"], "not_found");
    assert!(!error.to_string().contains("secret"), "{error}");
}
