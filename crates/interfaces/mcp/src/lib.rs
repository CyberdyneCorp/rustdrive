//! MCP interface of the `mcp` role (phase 4b, decisions D-4b.1, D-4b.2 and D-4b.5).
//!
//! [`router`] serves MCP over streamable HTTP at `/mcp` and the role's protected-resource
//! document (RFC 9728) at `/.well-known/oauth-protected-resource/mcp`. The rmcp server runs
//! stateless with JSON responses (C2): every request is answered on its own, so any `mcp` node
//! answers any request and there is no session to pin.
//!
//! Every `/mcp` request is authenticated first ([`auth`]) by an authenticator whose tokens must
//! carry the `/mcp` audience (C3); the resulting `RequestContext` travels with the request to
//! the tool. The tools and their scopes are one table ([`catalog`]); tools call the
//! application's use cases directly, never the REST API.

pub mod auth;
pub mod catalog;
pub mod gate;
pub mod inputs;
pub mod metadata_doc;
pub mod resources;
pub mod server;
pub mod tools;

use std::fmt;
use std::sync::Arc;

use axum::Router;
use axum::routing::get;
use rustdrive_application::auth::RequestAuthenticator;
use rustdrive_application::ports::page::PageCursor;
use rustdrive_application::tenancy::{TenantRouter, TenantServices};
use rustdrive_application::{AppError, RequestContext};
use rustdrive_domain::{TenantId, Timestamp};

/// The path MCP is served at.
pub const MCP_PATH: &str = "/mcp";

/// What the role needs from the configuration.
#[derive(Debug, Clone)]
pub struct McpSettings {
    /// The public URL of `/mcp` (`mcp.resource_url`): the `resource` of the metadata document.
    pub resource_url: String,
    /// The authorization server tokens come from (`identity.issuer`).
    pub issuer: String,
    /// Most bytes `read_file` returns per call (`mcp.read_chunk_bytes`, C7).
    pub read_chunk_bytes: u64,
    /// Largest file `read_file` reads without an explicit range (`mcp.read_max_file_bytes`).
    pub read_max_file_bytes: u64,
}

/// Signs and verifies the page tokens the listing tools hand out as cursors (C8): the same
/// signed tokens as the REST API, bound to the tenant and to the listing (`operation` and its
/// `params`). The binary implements it with the api's page-token signer.
pub trait PageTokenSigner: Send + Sync + fmt::Debug {
    fn sign(
        &self,
        tenant: TenantId,
        operation: &str,
        params: &[(&str, &str)],
        cursor: &PageCursor,
        now: Timestamp,
    ) -> Result<String, AppError>;

    /// The cursor inside `token`; `invalid_request` unless it verifies for this tenant and
    /// listing, `cursor_expired` once expired.
    fn verify(
        &self,
        tenant: TenantId,
        operation: &str,
        params: &[(&str, &str)],
        token: &str,
        now: Timestamp,
    ) -> Result<PageCursor, AppError>;
}

/// Everything the MCP routes share.
#[derive(Debug, Clone)]
pub struct McpState {
    /// Verifies `/mcp`-audience tokens and resolves the tenant.
    pub auth: Arc<dyn RequestAuthenticator>,
    /// Hands each caller's tenant the services of its shard (phase 8, decision T4): the state
    /// holds no `Services`, so a tool cannot skip routing.
    pub router: Arc<TenantRouter>,
    pub page_tokens: Arc<dyn PageTokenSigner>,
    pub settings: Arc<McpSettings>,
}

impl McpState {
    /// What a call of `ctx` runs with: the services of the shard holding its tenant.
    pub async fn route(&self, ctx: &RequestContext) -> Result<Routed, AppError> {
        Ok(Routed {
            services: self.router.services(ctx.tenant).await?,
            page_tokens: self.page_tokens.clone(),
            settings: self.settings.clone(),
        })
    }
}

/// One routed call: the caller's shard's services, the page-token signer and the settings.
#[derive(Debug, Clone)]
pub struct Routed {
    pub services: TenantServices,
    pub page_tokens: Arc<dyn PageTokenSigner>,
    pub settings: Arc<McpSettings>,
}

/// The `mcp` role's routes: `/mcp` behind authentication, and the protected-resource
/// document, which needs none.
pub fn router(state: McpState) -> Router {
    let document = Router::new().route(
        metadata_doc::PATH,
        get(metadata_doc::serve).with_state(state.settings.clone()),
    );
    let mcp = Router::new()
        .route_service(MCP_PATH, server::service(state.clone()))
        .route_layer(axum::middleware::from_fn_with_state(
            state,
            auth::authenticate,
        ));
    mcp.merge(document)
}
