//! A served `api,mcp` node (phase 4b task 2.1): `/mcp` refuses a call without a token with 401
//! and the protected-resource metadata URL, the metadata names the issuer, a token for the REST
//! API's audience is 401, and a `rustdrive-mcp` token reaches the tool list. The api role
//! answers `GET /v1/me` and serves its own protected-resource document (C9, C10).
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

const ORG: &str = "org-mcp";
const CLI_CLIENT: &str = "rustdrive-cli-test";

struct Mcp {
    url: String,
    http: reqwest::Client,
}

impl Mcp {
    async fn rpc(&self, token: Option<&str>, body: &Value) -> reqwest::Response {
        let mut request = self
            .http
            .post(&self.url)
            .header("accept", "application/json, text/event-stream")
            .json(body);
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        request.send().await.unwrap()
    }

    /// The first request, retried while the mcp listener is still binding.
    async fn wait_listening(&self) {
        let start = Instant::now();
        while self.http.post(&self.url).send().await.is_err() {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "mcp never listened"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

fn initialize() -> Value {
    json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "process-test", "version": "1"}
        }
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn the_mcp_role_authenticates_with_its_own_audience() {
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
    let resource = format!("http://127.0.0.1:{mcp_port}/mcp");
    cluster.set("RUSTDRIVE_MCP__LISTEN", &format!("127.0.0.1:{mcp_port}"));
    cluster.set("RUSTDRIVE_MCP__RESOURCE_URL", &resource);
    cluster.set("RUSTDRIVE_IDENTITY__CLI_CLIENT_ID", CLI_CLIENT);
    cluster.set("RUSTDRIVE_IDENTITY__RESOURCE_URL", "http://127.0.0.1");
    let node = cluster.start("api,mcp").await;
    let mcp = Mcp {
        url: resource.clone(),
        http: reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap(),
    };
    mcp.wait_listening().await;

    // No token: 401 naming the metadata document, which names the issuer.
    let response = mcp.rpc(None, &initialize()).await;
    assert_eq!(response.status(), 401);
    let metadata_url =
        format!("http://127.0.0.1:{mcp_port}/.well-known/oauth-protected-resource/mcp");
    let challenge = response.headers()["www-authenticate"].to_str().unwrap();
    assert_eq!(
        challenge,
        format!("Bearer resource_metadata=\"{metadata_url}\"")
    );
    let metadata: Value = mcp
        .http
        .get(&metadata_url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(metadata["resource"], resource);
    assert_eq!(metadata["authorization_servers"], json!([issuer.url]));

    // A valid token for the REST API's audience is refused.
    let api_token = issuer.member_token("agent-user", ORG, Duration::from_secs(600));
    let response = mcp.rpc(Some(&api_token), &initialize()).await;
    assert_eq!(response.status(), 401);

    // A `rustdrive-mcp` token initializes and lists the tools.
    let scopes = "rustdrive:read rustdrive:write";
    let token = issuer.member_token_for("rustdrive-mcp", "agent-user", ORG, scopes);
    let response = mcp.rpc(Some(&token), &initialize()).await;
    assert_eq!(response.status(), 200, "{:?}", response.text().await);
    let list = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"});
    let response = mcp.rpc(Some(&token), &list).await;
    assert_eq!(response.status(), 200);
    let body: Value = response.json().await.unwrap();
    let tools = body["result"]["tools"].as_array().expect("tools");
    assert!(tools.iter().any(|t| t["name"] == "search_files"), "{body}");

    // The mcp listener reports readiness like the api's.
    let ready = mcp
        .http
        .get(format!("http://127.0.0.1:{mcp_port}/readyz"))
        .send()
        .await
        .unwrap();
    assert_eq!(ready.status(), 200);

    check_api_discovery_and_me(&node.url(), &issuer, &api_token).await;

    // The other direction: a `/mcp` token is refused by the REST API.
    let me = mcp
        .http
        .get(format!("{}/v1/me", node.url()))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(me.status(), 401);
}

/// The api role's protected-resource document and `GET /v1/me` on the real stack.
async fn check_api_discovery_and_me(api: &str, issuer: &TestIssuer, token: &str) {
    let document: Value = reqwest::get(format!("{api}/.well-known/oauth-protected-resource"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(document["resource"], "http://127.0.0.1");
    assert_eq!(document["authorization_servers"], json!([issuer.url]));
    assert_eq!(document["rustdrive_cli_client_id"], CLI_CLIENT);

    let client = rustdrive_client::Client::new(api)
        .unwrap()
        .with_token(token);
    let me = client.get_me().await.unwrap();
    assert_eq!(me.subject, "agent-user");
    assert_eq!(me.roles, ["member"]);
    assert!(
        me.permissions.contains(&"drive.create_shared".to_owned()),
        "{me:?}"
    );
    assert_eq!(me.scopes, ["rustdrive:read", "rustdrive:write"]);
}
