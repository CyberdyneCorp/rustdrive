//! The MCP tools against a served `api,mcp` node on PostgreSQL and S3 (phase 4b C14, task 4.1):
//! the tool suites of `crates/interfaces/mcp/tests` run on the fakes; this runs one call of each
//! kind through the real adapters. A write tool uploads and sets metadata, the read tools list,
//! read, search and return metadata, a resource holds the file, a read-only token is refused a
//! write tool and nothing is written, and another member cannot read the file.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (and `psql`) and `RUSTDRIVE_CONFORMANCE_ENDPOINT` (an S3
//! store with the dev credentials); skipped when either is unset.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::net::TcpListener;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use support::issuer::TestIssuer;
use support::node::{Cluster, TestDatabase, free_port};

const ORG: &str = "org-mcp-tools";
const AUDIENCE: &str = "rustdrive-mcp";
const READ_WRITE: &str = "rustdrive:read rustdrive:write";
const READ_ONLY: &str = "rustdrive:read";

/// A JSON-RPC client of the stateless `/mcp` endpoint with one token.
struct Session {
    url: String,
    token: String,
    http: reqwest::Client,
}

impl Session {
    async fn rpc(&self, method: &str, params: Value) -> Value {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let response = self
            .http
            .post(&self.url)
            .header("accept", "application/json, text/event-stream")
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200, "{method}");
        let answer: Value = response.json().await.unwrap();
        assert!(answer.get("error").is_none(), "{method}: {answer}");
        answer["result"].clone()
    }

    /// Calls `tool`; its result (`isError` and `structuredContent`).
    async fn call(&self, tool: &str, arguments: Value) -> Value {
        let params = json!({"name": tool, "arguments": arguments});
        self.rpc("tools/call", params).await
    }

    /// Calls `tool`, which must succeed; its structured content.
    async fn ok(&self, tool: &str, arguments: Value) -> Value {
        let result = self.call(tool, arguments).await;
        assert_eq!(result["isError"], false, "{tool}: {result}");
        result["structuredContent"].clone()
    }

    /// Calls `tool`, which must fail with a tool error; its error code.
    async fn error_code(&self, tool: &str, arguments: Value) -> String {
        let result = self.call(tool, arguments).await;
        assert_eq!(result["isError"], true, "{tool}: {result}");
        result["structuredContent"]["code"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }
}

/// The first request, retried while the mcp listener is still binding.
async fn wait_listening(http: &reqwest::Client, url: &str) {
    let start = Instant::now();
    while http.post(url).send().await.is_err() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "mcp never listened"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn names(listing: &Value, key: &str) -> Vec<String> {
    let items = listing[key].as_array().unwrap();
    items
        .iter()
        .map(|f| f["name"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_tools_read_and_write_through_a_served_node() {
    let (Ok(admin_url), Ok(s3)) = (
        std::env::var("RUSTDRIVE_TEST_DATABASE_URL"),
        std::env::var("RUSTDRIVE_CONFORMANCE_ENDPOINT"),
    ) else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL or RUSTDRIVE_CONFORMANCE_ENDPOINT unset");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
    let mut cluster =
        Cluster::new(TestDatabase::new(&admin_url), &s3, &issuer.url, dir.path()).await;
    let mcp_port = free_port();
    let url = format!("http://127.0.0.1:{mcp_port}/mcp");
    cluster.set("RUSTDRIVE_MCP__LISTEN", &format!("127.0.0.1:{mcp_port}"));
    cluster.set("RUSTDRIVE_MCP__RESOURCE_URL", &url);
    let _node = cluster.start("api,mcp").await;
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap();
    wait_listening(&http, &url).await;
    let session = |subject: &str, scope: &str| Session {
        url: url.clone(),
        token: issuer.member_token_for(AUDIENCE, subject, ORG, scope),
        http: http.clone(),
    };
    let alice = session("alice", READ_WRITE);

    // Write tools: upload a text file into the personal drive's root, set a namespace.
    let root = alice.ok("list_folder", json!({})).await["folderId"].clone();
    let args = json!({"parentId": root, "name": "notes.txt", "content": "served node notes"});
    let file = alice.ok("upload_file", args).await["file"].clone();
    let file_id = file["id"].clone();
    let document = json!({"status": "draft"});
    let args = json!({"nodeId": file_id, "namespace": "team.review", "document": document});
    alice.ok("set_metadata", args).await;

    // Read tools see what was written.
    let listing = alice.ok("list_folder", json!({"folderId": root})).await;
    assert_eq!(names(&listing, "children"), ["notes.txt"]);
    let read = alice.ok("read_file", json!({"fileId": file_id})).await;
    assert_eq!(read["text"], "served node notes");
    let meta = alice.ok("get_metadata", json!({"nodeId": file_id})).await;
    assert_eq!(meta["namespaces"]["team.review"], document);
    let query = json!({"query": r#"name ~ "notes""#});
    let found = alice.ok("search_files", query.clone()).await;
    assert_eq!(names(&found, "files"), ["notes.txt"]);

    // A resource holds the file's metadata and text.
    let uri = format!("rustdrive://file/{}", file_id.as_str().unwrap());
    let resource = alice.rpc("resources/read", json!({"uri": uri})).await;
    let contents = resource["contents"].as_array().unwrap();
    assert_eq!(contents.last().unwrap()["text"], "served node notes");

    // The scope gate: a read-only token is refused a write tool, and nothing is written.
    let reader = session("alice", READ_ONLY);
    let args = json!({"parentId": root, "name": "denied.txt", "content": "x"});
    let code = reader.error_code("upload_file", args).await;
    assert_eq!(code, "insufficient_scope");
    let listing = reader.ok("list_folder", json!({"folderId": root})).await;
    assert_eq!(names(&listing, "children"), ["notes.txt"]);

    // Another member of the organization neither reads nor finds the file.
    let bob = session("bob", READ_WRITE);
    let code = bob
        .error_code("read_file", json!({"fileId": file_id}))
        .await;
    assert_eq!(code, "not_found");
    let found = bob.ok("search_files", query).await;
    assert_eq!(names(&found, "files"), [] as [&str; 0]);
}
