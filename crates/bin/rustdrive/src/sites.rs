//! The `sites` role (phase 6, decision C16; task 5.3): published snapshots at
//! `<slug>.<sites.domain>` on `sites.listen`, with `/healthz` and `/readyz` like the other
//! roles. It needs the database, blob storage and the KMS (files are decrypted and streamed)
//! but no identity or authorization settings, refuses to start without `sites.domain`, and
//! refuses to start when `sites.domain` shares a registrable domain with an app host.
//!
//! A node serving several shards runs one site server per shard and routes each slug to its
//! shard through the catalog's routing keys (phase 8, T7; `rustdrive_sites::SiteShards`).

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use rustdrive_application::content::ContentKeys;
use rustdrive_application::ports::BlobStore;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::usecases::sites::serve::SiteServer;
use rustdrive_http::ApiState;
use rustdrive_http::metrics_layer::ServedRole;
use rustdrive_postgres::Database;
use rustdrive_sites::SitesState;
use rustdrive_sites::host::SiteShards;

use crate::wiring::postgres::NodeShards;

use crate::config::Config;
use crate::wiring;

/// Binds `sites.listen` and returns the server, which runs until `stop` resolves. `health`
/// holds the role's probes (`crate::health`).
pub async fn run_sites(
    config: &Config,
    shards: &NodeShards,
    health: ApiState,
    stop: impl Future<Output = ()> + Send + 'static,
) -> anyhow::Result<impl Future<Output = anyhow::Result<()>> + Send + 'static> {
    let domain = config
        .sites
        .domain
        .as_deref()
        .context("sites.domain is required by the sites role")?;
    rustdrive_sites::startup::check(domain, app_urls(config))?;
    let blob: Arc<dyn BlobStore> = Arc::new(wiring::blob::blob_store(config)?);
    let state = SitesState::new(
        site_shards(config, shards, &blob)?,
        domain,
        &config.sites.default_csp,
    )?;
    let app = rustdrive_sites::router(state, rustdrive_http::health_router(health));
    let app = rustdrive_http::metrics_layer::layer(app, ServedRole::Sites);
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

/// The site servers of `shards`: one for every slug on a single-shard node; otherwise one per
/// shard, chosen by routing the slug through the catalog.
fn site_shards(
    config: &Config,
    shards: &NodeShards,
    blob: &Arc<dyn BlobStore>,
) -> anyhow::Result<SiteShards> {
    if shards.catalog().is_none() {
        return Ok(server(config, &shards.first().db, blob).into());
    }
    let router = wiring::router(config, shards, blob)?;
    let servers = shards
        .shards()
        .iter()
        .map(|s| (s.id().clone(), server(config, &s.db, blob)));
    Ok(SiteShards::routed(router, servers))
}

/// The site server over `db`'s shard. A slug is a tenant-less key: its lookup runs on the
/// shard's own unit of work, and the server re-checks the slug there.
fn server(config: &Config, db: &Database, blob: &Arc<dyn BlobStore>) -> SiteServer {
    SiteServer::new(
        wiring::postgres::unit_of_work(db),
        blob.clone(),
        ContentKeys::new(wiring::kms::kms(config)),
        Arc::new(SystemClock),
        Duration::from_secs(config.sites.cache_seconds),
    )
}

/// Every configured app URL or origin, by setting: the hosts `sites.domain` must not share a
/// registrable domain with.
fn app_urls(config: &Config) -> Vec<(&'static str, &str)> {
    let single = [
        ("links.public_base_url", &config.links.public_base_url),
        (
            "file_requests.public_base_url",
            &config.file_requests.public_base_url,
        ),
        ("identity.resource_url", &config.identity.resource_url),
        ("mcp.resource_url", &config.mcp.resource_url),
    ];
    let mut urls: Vec<(&'static str, &str)> = single
        .into_iter()
        .filter_map(|(key, url)| Some((key, url.as_deref()?)))
        .collect();
    let origins = config.api.cors_allowed_origins.iter();
    urls.extend(origins.map(|o| ("api.cors_allowed_origins", o.as_str())));
    urls
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(domain: &str, config: &Config) -> Result<(), rustdrive_sites::startup::DomainClash> {
        rustdrive_sites::startup::check(domain, app_urls(config))
    }

    #[test]
    fn the_sites_domain_is_checked_against_every_app_host() {
        let mut config = Config::default();
        config.links.public_base_url = Some("https://app.example.com".into());
        let err = check("sites.example.com", &config).unwrap_err();
        assert_eq!(err.key, "links.public_base_url");

        let mut config = Config::default();
        config.links.public_base_url = Some("http://localhost:5173".into());
        config.identity.resource_url = Some("http://localhost:8080".into());
        assert!(check("sites.localhost", &config).is_ok());

        config.api.cors_allowed_origins = vec!["https://web.sites.localhost".into()];
        let err = check("sites.localhost", &config).unwrap_err();
        assert_eq!(err.key, "api.cors_allowed_origins");

        let mut config = Config::default();
        config.mcp.resource_url = Some("https://mcp.example.com/mcp".into());
        assert_eq!(
            check("sites.example.com", &config).unwrap_err().key,
            "mcp.resource_url"
        );
        let mut config = Config::default();
        config.file_requests.public_base_url = Some("https://drop.example.com".into());
        assert_eq!(
            check("sites.example.com", &config).unwrap_err().key,
            "file_requests.public_base_url"
        );
    }
}
