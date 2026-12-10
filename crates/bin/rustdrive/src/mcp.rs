//! The `mcp` role (phase 4b): MCP at `/mcp` and its protected-resource document on
//! `mcp.listen`, with `/healthz` and `/readyz` like the api role.

use std::sync::Arc;

use anyhow::Context as _;
use rustdrive_application::ports::BlobStore;
use rustdrive_http::ApiState;
use rustdrive_http::metrics_layer::ServedRole;

use crate::config::Config;
use crate::wiring;
use crate::wiring::postgres::NodeShards;

/// Binds `mcp.listen` and returns the server, which runs until `stop` resolves. `health`
/// holds the role's probes (`crate::health`).
pub async fn run_mcp(
    config: &Config,
    shards: &NodeShards,
    health: ApiState,
    stop: impl Future<Output = ()> + Send + 'static,
) -> anyhow::Result<impl Future<Output = anyhow::Result<()>> + Send + 'static> {
    let blob: Arc<dyn BlobStore> = Arc::new(wiring::blob::blob_store(config)?);
    let page_tokens = wiring::conventions::page_tokens(config)?;
    let routing = wiring::routing::routing(config, shards, &blob)?;
    let state = wiring::mcp::mcp_state(config, &routing, page_tokens)?;
    let app = rustdrive_mcp::router(state).merge(rustdrive_http::health_router(health));
    let app = rustdrive_http::metrics_layer::layer(app, ServedRole::Mcp);
    let app = rustdrive_http::with_middleware(app);
    let addr = config.mcp.listen;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("bind mcp listener on {addr}"))?;
    tracing::info!(%addr, "mcp listening");
    Ok(async move {
        rustdrive_http::serve(listener, app, stop)
            .await
            .context("mcp server")
    })
}
