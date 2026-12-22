//! Insights are no part of MCP (change `ai-metadata-pipeline`, AI18, task 4.2): with the feature
//! on and consented to, no tool is about them, and what the tools and resources say of a file is
//! the same before and after its insights are made.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod read_support;

use read_support::{Client, Harness};
use rmcp::model::ReadResourceRequestParams;
use rustdrive_application::fakes::FakeWorld;
use rustdrive_application::usecases::ai::testing as ai;
use rustdrive_domain::{NodeId, Scope};
use serde_json::json;

/// Everything `client` can read about `file` in `folder`, as one text.
async fn everything(client: &Client, folder: NodeId, file: NodeId) -> String {
    let (folder, file) = (folder.as_uuid(), file.as_uuid());
    let calls = [
        ("list_folder", json!({"folderId": folder})),
        ("search_files", json!({"query": r#"name ~ "letter""#})),
        ("get_metadata", json!({"nodeId": file})),
        ("read_file", json!({"fileId": file})),
    ];
    let mut all = String::new();
    for (tool, arguments) in calls {
        let answer = client.ok(tool, arguments).await;
        all.push_str(&serde_json::to_string(&answer).unwrap());
    }
    for uri in [
        format!("rustdrive://file/{file}"),
        format!("rustdrive://folder/{folder}"),
    ] {
        let read = client.0.read_resource(ReadResourceRequestParams::new(uri));
        all.push_str(&serde_json::to_string(&read.await.unwrap()).unwrap());
    }
    all
}

#[tokio::test]
async fn insights_show_in_no_tool_or_resource() {
    let mut world = FakeWorld::new();
    ai::turn_on(&mut world.services.settings);
    let h = Harness::start_with(world).await;
    let s = &h.world.services;
    ai::consent(s, &h.world.admin_ctx("admin")).await;
    let (_, root) = h.world.personal_drive("alice").await;
    let letter = h
        .upload("alice", root.id, "letter.txt", "text/plain", b"Dear Ann")
        .await;
    let client = h
        .client("alice", &[Scope::Read, Scope::Write, Scope::Share])
        .await;
    let before = everything(&client, root.id, letter.id).await;
    let start = client.ok("get_changes", json!({})).await;

    let ctx = h.world.ctx("alice");
    ai::make_insights(s, &ctx, letter.id, "A SUMMARY").await;
    assert_eq!(everything(&client, root.id, letter.id).await, before);
    let cursor = json!({"cursor": start["nextCursor"]});
    let changes = client.ok("get_changes", cursor).await;
    let tools = client.tool_names().await.concat();
    let changes = serde_json::to_string(&changes).unwrap();
    let all = format!("{before}{changes}{tools}").to_lowercase();
    for leak in ["summary", "insight", "describe"] {
        assert!(!all.contains(leak), "{leak} in {all}");
    }
}
