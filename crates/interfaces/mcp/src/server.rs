//! The MCP server: rmcp's streamable-HTTP service, stateless with JSON responses (C2), over
//! [`RustdriveMcp`], whose tools come from the [catalog](crate::catalog).
//!
//! The tool list and every call pass the scope [gate](crate::gate); admitted calls run their
//! [tool](crate::tools). Resources are read through [`crate::resources`].

use std::sync::Arc;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, Implementation, ListResourceTemplatesResult,
    ListToolsResult, PaginatedRequestParams, ReadResourceRequestParams, ReadResourceResponse,
    ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{MaybeSendFuture, RequestContext};
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData, RoleServer, ServerHandler};

use crate::auth::principal;
use crate::catalog::{self, ToolSpec};
use crate::{McpState, gate, resources, tools};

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
    state: McpState,
}

impl RustdriveMcp {
    pub fn new(state: McpState) -> Self {
        Self { state }
    }

    /// A call's answer: the caller is authenticated, the tool exists (else a protocol error),
    /// and the gate admits it (else a tool error, recorded); then the tool runs.
    async fn answer(
        &self,
        request: CallToolRequestParams,
        context: &RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let ctx = principal(context)?;
        let spec = catalog::find(&request.name).ok_or_else(|| {
            ErrorData::invalid_params(format!("unknown tool `{}`", request.name), None)
        })?;
        let routed = match self.state.route(ctx).await {
            Ok(routed) => routed,
            Err(err) => return Ok(tools::app_error(&err).into()),
        };
        if let Err(denied) = gate::admit(&routed.services, ctx, spec).await {
            return Ok(denied.into());
        }
        let arguments = request.arguments.unwrap_or_default();
        Ok(tools::call(&routed, ctx, spec, arguments).await.into())
    }
}

impl ServerHandler for RustdriveMcp {
    fn get_info(&self) -> ServerConfig {
        let capabilities = ServerCapabilities::builder()
            .enable_tools()
            .enable_resources()
            .build();
        ServerConfig::new(capabilities)
            .with_server_info(Implementation::new("rustdrive", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }

    /// The tools the token's scopes allow (C4).
    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, ErrorData>> + MaybeSendFuture + '_ {
        let tools = principal(&context).map(gate::visible_tools);
        std::future::ready(tools.map(ListToolsResult::with_all_items))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        self.answer(request, &context).await
    }

    fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListResourceTemplatesResult, ErrorData>> + MaybeSendFuture + '_
    {
        let templates = principal(&context).map(|_| resources::templates());
        std::future::ready(templates.map(ListResourceTemplatesResult::with_all_items))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let ctx = principal(&context)?;
        let result = resources::read(&self.state, ctx, &request.uri).await?;
        Ok(result.into())
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        catalog::find(name).map(ToolSpec::tool)
    }
}
