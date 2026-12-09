//! What the read-tool, gate and resource tests share: a [`FakeWorld`] behind the in-process
//! `/mcp` router, served on a loopback port, and rmcp's own client (decision C14).
#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test code, each test target uses part of it"
)]

use std::collections::BTreeSet;
use std::sync::Arc;

use bytes::Bytes;
use rmcp::RoleClient;
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::RunningService;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::ports::page::PageCursor;
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::usecases::upload::testing::provision_keys;
use rustdrive_application::usecases::upload::{SimpleUpload, simple_upload, target_from};
use rustdrive_application::{AppError, ErrorCode, RequestContext};
use rustdrive_domain::{Node, NodeId, Scope, TenantId, Timestamp};
use rustdrive_mcp::{McpSettings, McpState, PageTokenSigner, router};
use serde_json::{Map, Value};

/// `read_file`'s chunk and size limits in these tests: small, so limits are cheap to reach.
pub const CHUNK_BYTES: u64 = 16;
pub const MAX_FILE_BYTES: u64 = 64;

/// Page tokens that are the cursor with its binding in clear: these tests check what the
/// tools bind a cursor to, not the signature (the binary's signer has its own tests).
#[derive(Debug)]
pub struct ClearTokens;

fn bound(tenant: TenantId, operation: &str, params: &[(&str, &str)]) -> String {
    let params: Vec<String> = params.iter().map(|(k, v)| format!("{k}={v}")).collect();
    format!("{tenant}|{operation}|{}|", params.join("&"))
}

impl PageTokenSigner for ClearTokens {
    fn sign(
        &self,
        tenant: TenantId,
        operation: &str,
        params: &[(&str, &str)],
        cursor: &PageCursor,
        _: Timestamp,
    ) -> Result<String, AppError> {
        Ok(format!("{}{}", bound(tenant, operation, params), cursor.0))
    }

    fn verify(
        &self,
        tenant: TenantId,
        operation: &str,
        params: &[(&str, &str)],
        token: &str,
        _: Timestamp,
    ) -> Result<PageCursor, AppError> {
        token
            .strip_prefix(&bound(tenant, operation, params))
            .map(|cursor| PageCursor(cursor.to_owned()))
            .ok_or_else(|| AppError::new(ErrorCode::InvalidRequest, "foreign page token"))
    }
}

/// A served router over a fake world, and the tokens it accepts.
pub struct Harness {
    pub world: FakeWorld,
    pub base: String,
    auth: Arc<FakeAuthenticator>,
}

impl Harness {
    /// Over the authorization backend `RUSTDRIVE_TEST_AUTHZ` picks.
    pub async fn start() -> Self {
        Self::start_with(FakeWorld::new()).await
    }

    pub async fn start_with(world: FakeWorld) -> Self {
        provision_keys(&world).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let auth = Arc::new(FakeAuthenticator::default());
        let state = McpState {
            auth: auth.clone(),
            router: Arc::new(TenantRouter::single(world.services.clone())),
            page_tokens: Arc::new(ClearTokens),
            settings: Arc::new(McpSettings {
                resource_url: format!("{base}/mcp"),
                issuer: "https://id.example".into(),
                read_chunk_bytes: CHUNK_BYTES,
                read_max_file_bytes: MAX_FILE_BYTES,
            }),
        };
        let app = router(state);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { world, base, auth }
    }

    /// `subject` as a member whose token carries exactly `scopes`.
    pub fn ctx(&self, subject: &str, scopes: &[Scope]) -> RequestContext {
        RequestContext {
            scopes: scopes.iter().copied().collect::<BTreeSet<_>>(),
            ..self.world.ctx(subject)
        }
    }

    /// An rmcp client whose token is `subject`'s with `scopes`.
    pub async fn client(&self, subject: &str, scopes: &[Scope]) -> Client {
        let names: Vec<&str> = scopes.iter().map(|s| s.as_str()).collect();
        let token = format!("{subject}:{}", names.join(","));
        self.auth.insert(&token, self.ctx(subject, scopes));
        let uri = format!("{}/mcp", self.base);
        let config = StreamableHttpClientTransportConfig::with_uri(uri).auth_header(token);
        let transport = StreamableHttpClientTransport::from_config(config);
        Client(().serve(transport).await.unwrap())
    }

    /// Uploads `data` as `name` under `parent`, as `owner`, with `mime`.
    pub async fn upload(
        &self,
        owner: &str,
        parent: NodeId,
        name: &str,
        mime: &str,
        data: &[u8],
    ) -> Node {
        let target = target_from(Some(parent), Some(name.to_owned()), None).unwrap();
        let cmd = SimpleUpload {
            target,
            mime_type: mime.to_owned(),
            body: Box::pin(futures::stream::iter([Ok(Bytes::copy_from_slice(data))])),
        };
        let ctx = self.world.ctx(owner);
        simple_upload(&self.world.services, &ctx, cmd)
            .await
            .unwrap()
            .node
    }
}

/// rmcp's client on `/mcp`.
pub struct Client(pub RunningService<RoleClient, ()>);

impl Client {
    pub async fn tool_names(&self) -> Vec<String> {
        let tools = self.0.list_all_tools().await.unwrap();
        tools.iter().map(|t| t.name.to_string()).collect()
    }

    /// Calls `name` with `arguments` (a JSON object).
    pub async fn call(&self, name: &'static str, arguments: Value) -> CallToolResult {
        let Value::Object(arguments) = arguments else {
            panic!("arguments must be an object")
        };
        let params = CallToolRequestParams::new(name).with_arguments(arguments);
        self.0.call_tool(params).await.unwrap()
    }

    /// Calls `name`, which must succeed; its structured result.
    pub async fn ok(&self, name: &'static str, arguments: Value) -> Map<String, Value> {
        let result = self.call(name, arguments).await;
        assert_eq!(result.is_error, Some(false), "{result:?}");
        match result.structured_content {
            Some(Value::Object(map)) => map,
            other => panic!("no structured result: {other:?}"),
        }
    }

    /// Calls `name`, which must fail with a tool error; its structured content.
    pub async fn tool_error(&self, name: &'static str, arguments: Value) -> Value {
        let result = self.call(name, arguments).await;
        assert_eq!(result.is_error, Some(true), "{result:?}");
        result.structured_content.unwrap_or_default()
    }
}
