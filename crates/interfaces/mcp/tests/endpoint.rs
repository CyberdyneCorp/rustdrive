//! `/mcp` and its protected-resource document (task 2.1, decision C3), on the in-process
//! router over fakes: an unauthenticated call is 401 with the metadata URL, a token the
//! authenticator refuses (an api-audience token) is 401, and an accepted token reaches the tool
//! list through rmcp's own client (C14).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;

use rmcp::ServiceExt;
use rmcp::model::CallToolRequestParams;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rustdrive_application::AppError;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::ports::page::PageCursor;
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_domain::{TenantId, Timestamp};
use rustdrive_mcp::{McpSettings, McpState, PageTokenSigner, router};
use serde_json::{Value, json};

const MCP_TOKEN: &str = "mcp-audience-token";
/// Registered nowhere: the fake refuses it as the real verifier refuses an api-audience token.
const API_TOKEN: &str = "api-audience-token";
const ISSUER: &str = "https://id.example";

#[derive(Debug)]
struct NoPageTokens;

impl PageTokenSigner for NoPageTokens {
    fn sign(
        &self,
        _: TenantId,
        _: &str,
        _: &[(&str, &str)],
        _: &PageCursor,
        _: Timestamp,
    ) -> Result<String, AppError> {
        unreachable!("no listing in these tests")
    }

    fn verify(
        &self,
        _: TenantId,
        _: &str,
        _: &[(&str, &str)],
        _: &str,
        _: Timestamp,
    ) -> Result<PageCursor, AppError> {
        unreachable!("no listing in these tests")
    }
}

/// Serves the router on a loopback port; returns its base URL.
async fn serve() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let world = FakeWorld::new();
    let auth = FakeAuthenticator::default();
    auth.insert(MCP_TOKEN, world.admin_ctx("agent-user"));
    let state = McpState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services.clone())),
        page_tokens: Arc::new(NoPageTokens),
        settings: Arc::new(McpSettings {
            resource_url: format!("{base}/mcp"),
            issuer: ISSUER.into(),
            read_chunk_bytes: 262_144,
            read_max_file_bytes: 10 << 20,
        }),
    };
    let app = router(state);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

async fn post_initialize(base: &str, token: Option<&str>) -> reqwest::Response {
    let body = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1"}
        }
    });
    let mut request = reqwest::Client::new()
        .post(format!("{base}/mcp"))
        .header("accept", "application/json, text/event-stream")
        .json(&body);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    request.send().await.unwrap()
}

#[tokio::test]
async fn without_a_token_the_401_names_the_metadata_document() {
    let base = serve().await;
    let response = post_initialize(&base, None).await;
    assert_eq!(response.status(), 401);
    let challenge = response.headers()["www-authenticate"].to_str().unwrap();
    let url = format!("{base}/.well-known/oauth-protected-resource/mcp");
    assert_eq!(challenge, format!("Bearer resource_metadata=\"{url}\""));

    let document: Value = reqwest::get(&url).await.unwrap().json().await.unwrap();
    assert_eq!(document["resource"], format!("{base}/mcp"));
    assert_eq!(document["authorization_servers"], json!([ISSUER]));
    assert_eq!(
        document["scopes_supported"],
        json!(["rustdrive:read", "rustdrive:write", "rustdrive:share"])
    );
}

#[tokio::test]
async fn a_refused_token_is_401_with_invalid_token() {
    let base = serve().await;
    let response = post_initialize(&base, Some(API_TOKEN)).await;
    assert_eq!(response.status(), 401);
    let challenge = response.headers()["www-authenticate"].to_str().unwrap();
    assert!(challenge.contains("resource_metadata="), "{challenge}");
    assert!(challenge.contains("error=\"invalid_token\""), "{challenge}");
}

#[tokio::test]
async fn an_accepted_token_initializes_statelessly_with_a_json_answer() {
    let base = serve().await;
    let response = post_initialize(&base, Some(MCP_TOKEN)).await;
    assert_eq!(response.status(), 200);
    assert!(response.headers().get("mcp-session-id").is_none(), "C2");
    let content_type = response.headers()["content-type"].to_str().unwrap();
    assert!(
        content_type.starts_with("application/json"),
        "{content_type}"
    );
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["result"]["serverInfo"]["name"], "rustdrive");
}

#[tokio::test]
async fn an_accepted_token_reaches_the_tool_list_and_tools_run() {
    let base = serve().await;
    let config =
        StreamableHttpClientTransportConfig::with_uri(format!("{base}/mcp")).auth_header(MCP_TOKEN);
    let client = ().serve(StreamableHttpClientTransport::from_config(config)).await.unwrap();
    let tools = client.list_all_tools().await.unwrap();
    let names: Vec<_> = tools.iter().map(|t| t.name.to_string()).collect();
    assert_eq!(names.len(), 12, "{names:?}");
    assert!(names.contains(&"search_files".to_owned()), "{names:?}");
    let list_folder = tools.iter().find(|t| t.name == "list_folder").unwrap();
    let hints = list_folder.annotations.as_ref().unwrap();
    assert_eq!(hints.read_only_hint, Some(true));

    let result = client
        .call_tool(CallToolRequestParams::new("list_folder"))
        .await
        .unwrap();
    assert_eq!(result.is_error, Some(true));
    let text = serde_json::to_string(&result.content).unwrap();
    assert!(text.contains("no personal drive"), "{text}");

    let unknown = client
        .call_tool(CallToolRequestParams::new("pin_to_ipfs"))
        .await;
    assert!(unknown.is_err(), "{unknown:?}");
    client.cancel().await.unwrap();
}
