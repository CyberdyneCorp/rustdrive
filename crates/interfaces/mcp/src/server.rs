//! The MCP server: rmcp's streamable-HTTP service, stateless with JSON responses (C2), over
//! [`RustdriveMcp`], whose tools come from the [catalog](crate::catalog).
//!
//! Phase-4b wave 1 lists the whole catalog and answers every call with a "not implemented"
//! tool error; wave 2 adds the scope gate (`gate.rs`) and the tools (`tools/*.rs`).

use std::sync::Arc;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{MaybeSendFuture, RequestContext};
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData, RoleServer, ServerHandler};

use crate::McpState;
use crate::auth::principal;
use crate::catalog::{self, ToolSpec};

/// What an agent is told about this server when it connects.
const INSTRUCTIONS: &str = "Rustdrive: search, read and organize the files you can access. \
                            The tools you see depend on your token's scopes; every call is \
                            checked against your permissions on each file.";

/// The `/mcp` service. Every request builds a fresh [`RustdriveMcp`]: no session state.
///
/// rmcp's `Host` and `Origin` checks are off: they guard unauthenticated local servers against
/// DNS rebinding, and every `/mcp` request here carries a bearer token a rebinding page does not
/// have.
pub fn service(state: McpState) -> StreamableHttpService<RustdriveMcp, NeverSessionManager> {
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_sse_keep_alive(None)
        .with_sse_retry(None)
        .disable_allowed_hosts()
        .disable_allowed_origins();
    StreamableHttpService::new(
        move || Ok(RustdriveMcp::new(state.clone())),
        Arc::new(NeverSessionManager::default()),
        config,
    )
}

/// The MCP handler of one request.
#[derive(Debug, Clone)]
pub struct RustdriveMcp {
    #[allow(dead_code, reason = "the tools of phase-4b wave 2 use it")]
    state: McpState,
}

impl RustdriveMcp {
    pub fn new(state: McpState) -> Self {
        Self { state }
    }
}

impl ServerHandler for RustdriveMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("rustdrive", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }

    // Wave 2 makes these `async`: the gate awaits the audit log and the tools their use cases.
    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, ErrorData>> + MaybeSendFuture + '_ {
        std::future::ready(principal(&context).map(|_| {
            ListToolsResult::with_all_items(catalog::CATALOG.iter().map(ToolSpec::tool).collect())
        }))
    }

    fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<CallToolResponse, ErrorData>> + MaybeSendFuture + '_ {
        std::future::ready(answer(&request, &context))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        catalog::find(name).map(ToolSpec::tool)
    }
}

/// A call's answer: the caller must be authenticated and the tool must exist.
fn answer(
    request: &CallToolRequestParams,
    context: &RequestContext<RoleServer>,
) -> Result<CallToolResponse, ErrorData> {
    principal(context)?;
    let spec = catalog::find(&request.name).ok_or_else(|| {
        ErrorData::invalid_params(format!("unknown tool `{}`", request.name), None)
    })?;
    Ok(not_implemented(spec).into())
}

/// The tool error every tool answers until its wave-2 stream implements it.
fn not_implemented(spec: &ToolSpec) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(format!(
        "`{}` is not implemented yet",
        spec.name
    ))])
}
