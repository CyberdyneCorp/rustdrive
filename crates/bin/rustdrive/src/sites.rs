//! The `sites` role (phase 6, decision C16): published snapshots at `<slug>.<sites.domain>` on
//! `sites.listen`, with `/healthz` and `/readyz` like the other roles. It needs the database
//! and blob storage but no identity settings, and refuses to start without `sites.domain`.
//!
//! Placeholder (W1-CORE): the router answers 404 to every site request. W2-SITES-ROLE fills
//! `run_sites` with the lookups, the decrypting stream and the registrable-domain check.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::Context as _;
use rustdrive_application::HealthProbe;
use rustdrive_http::ApiState;
use rustdrive_postgres::Database;

use crate::config::Config;
use crate::wiring;

/// Binds `sites.listen` and returns the server, which runs until `stop` resolves.
pub async fn run_sites(
    config: &Config,
    db: Database,
    draining: Arc<AtomicBool>,
    stop: impl Future<Output = ()> + Send + 'static,
) -> anyhow::Result<impl Future<Output = anyhow::Result<()>> + Send + 'static> {
    let domain = config
        .sites
        .domain
        .as_deref()
        .context("sites.domain is required by the sites role")?;
    let blob = Arc::new(wiring::blob::blob_store(config)?);
    let probes: Vec<Arc<dyn HealthProbe>> = vec![Arc::new(db), blob];
    let health = ApiState {
        probes,
        draining,
        probe_timeout: Duration::from_millis(config.api.probe_timeout_ms),
    };
    let app = rustdrive_sites::router().merge(rustdrive_http::health_router(health));
    let addr = config.sites.listen;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("bind sites listener on {addr}"))?;
    tracing::info!(%addr, domain, "sites listening");
    Ok(async move {
        rustdrive_http::serve(listener, app, stop)
            .await
            .context("sites server")
    })
}
