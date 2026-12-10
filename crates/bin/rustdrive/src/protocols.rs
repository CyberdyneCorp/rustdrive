//! The s3 and dav roles (phase 4a): each serves its protocol on its own listener over the same
//! use cases as the api role, authenticating with access keys and app passwords through the
//! credential authenticator (`wiring::credentials`).

use std::sync::Arc;

use anyhow::Context;
use rustdrive_application::ports::BlobStore;
use rustdrive_http::metrics_layer::ServedRole;
use rustdrive_s3::S3Gateway;
use rustdrive_webdav::DavGateway;
use secrecy::ExposeSecret;
use tokio::net::TcpListener;

use crate::config::Config;
use crate::wiring;
use crate::wiring::postgres::NodeShards;

/// What a role's runner returns: the serving future, once its listener is bound.
type Serving = std::pin::Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send>>;

pub async fn run_s3(
    config: &Config,
    shards: &NodeShards,
    stopped: impl Future<Output = ()> + Send + 'static,
) -> anyhow::Result<Serving> {
    let blobs: Arc<dyn BlobStore> = Arc::new(wiring::blob::blob_store(config)?);
    let router = wiring::router(config, shards, &blobs)?;
    let credentials = wiring::credentials::authenticator(config, shards, &router)?;
    let gateway = S3Gateway::new(router, credentials, config.s3.gateway_settings());
    let gateway = s3_request_rules(config, gateway)?;
    let addr = config.s3.listen;
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("bind s3 listener on {addr}"))?;
    tracing::info!(%addr, "s3 listening");
    let app = rustdrive_http::metrics_layer::layer(rustdrive_s3::router(gateway), ServedRole::S3);
    Ok(Box::pin(async move {
        rustdrive_http::serve(listener, app, stopped)
            .await
            .context("s3 server")
    }))
}

/// The API's rules for what a request carries: continuation tokens are signed with
/// `api.signing_key` (validated, and warned about when missing, as for page tokens), and client
/// addresses resolve through `api.trusted_proxies` with the REST rule.
fn s3_request_rules(config: &Config, gateway: S3Gateway) -> anyhow::Result<S3Gateway> {
    wiring::conventions::page_tokens(config)?;
    let gateway = match &config.api.signing_key {
        Some(key) => gateway.with_signing_key(key.expose_secret().as_bytes()),
        None => gateway,
    };
    let trusted = config.trusted_proxies()?;
    Ok(gateway.with_client_ip(Arc::new(move |peer, headers| {
        rustdrive_http::client_ip::resolve(peer, headers, &trusted)
    })))
}

#[allow(
    clippy::cognitive_complexity,
    reason = "clippy counts expanded tracing macros; SonarSource cognitive complexity is 1"
)]
pub async fn run_dav(
    config: &Config,
    shards: &NodeShards,
    stopped: impl Future<Output = ()> + Send + 'static,
) -> anyhow::Result<Serving> {
    let blobs: Arc<dyn BlobStore> = Arc::new(wiring::blob::blob_store(config)?);
    let router = wiring::router(config, shards, &blobs)?;
    let credentials = wiring::credentials::authenticator(config, shards, &router)?;
    let gateway = DavGateway::new(router, credentials, config.dav.gateway_settings())
        .trusting(config.trusted_proxies()?);
    if config.dav.allow_insecure_http {
        // Decision C13: development only, and said so at every start.
        tracing::warn!(
            "dav.allow_insecure_http is set: WebDAV accepts app passwords over plain HTTP; \
             never use this in production"
        );
    }
    let addr = config.dav.listen;
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("bind dav listener on {addr}"))?;
    tracing::info!(%addr, "dav listening");
    let app =
        rustdrive_http::metrics_layer::layer(rustdrive_webdav::router(gateway), ServedRole::Dav);
    Ok(Box::pin(async move {
        rustdrive_http::serve(listener, app, stopped)
            .await
            .context("dav server")
    }))
}
