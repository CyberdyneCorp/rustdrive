//! The catalog database (phase 8, decisions T2, T3, T13): its pool, and its migrations at
//! `rustdrive migrate` and `serve --migrate`.
//!
//! The installation-wide state lives there: the rate-limit windows (`wiring/rate_limiter.rs`)
//! and the IPFS worker heartbeats (`wiring/ipfs_node.rs`). Without `database.catalog.url` the
//! catalog schema lives in shard `s0`'s database (the single-database form).

use anyhow::{Context, anyhow, bail};
use rustdrive_postgres::DbSettings;
use rustdrive_postgres::catalog::CatalogDb;
use secrecy::{ExposeSecret, SecretString};

use crate::config::Config;

/// The catalog's lazy pool: `database.catalog.url`, else shard `s0`'s database.
pub fn catalog(config: &Config) -> anyhow::Result<CatalogDb> {
    let settings = config.database.catalog_connection();
    let url = match settings.url {
        Some(url) => url,
        None => s0_url(config)?,
    };
    let catalog = CatalogDb::connect_lazy(&DbSettings {
        url: url.expose_secret().to_owned(),
        max_connections: settings.max_connections,
    })?;
    Ok(catalog)
}

/// Shard `s0`'s connection string, which holds the catalog unless `database.catalog.url` is
/// set.
fn s0_url(config: &Config) -> anyhow::Result<SecretString> {
    let mut shards = config.database.shard_connections()?;
    let s0 = rustdrive_domain::shard::ShardId::single();
    shards.remove(&s0).map(|s0| s0.url).ok_or_else(|| {
        anyhow!("database.catalog.url is not set and there is no shard s0 to hold the catalog")
    })
}

/// Applies the catalog's pending migrations; returns the versions applied.
pub async fn migrate(config: &Config) -> anyhow::Result<Vec<i64>> {
    let applied = catalog(config)?.migrate().await.context("catalog")?;
    Ok(applied)
}

/// At startup, like the shard's schema check: migrates the catalog when told to, else refuses
/// to start on a catalog behind this binary. An unreachable catalog does not stop startup.
#[allow(
    clippy::cognitive_complexity,
    reason = "clippy counts expanded tracing macros; SonarSource cognitive complexity is 3"
)]
pub async fn check(config: &Config, migrate_on_start: bool) -> anyhow::Result<()> {
    if migrate_on_start {
        let applied = migrate(config).await.context("migrate on start")?;
        tracing::info!(?applied, "catalog migrations applied on start");
        return Ok(());
    }
    let status = match catalog(config)?.status().await {
        Ok(status) => status,
        Err(err) => {
            tracing::warn!(error = %err, "catalog unreachable at startup; schema not checked yet");
            return Ok(());
        }
    };
    if !status.is_current() {
        bail!(
            "catalog schema is behind this binary (pending migrations {:?}); run `rustdrive migrate`",
            status.pending
        );
    }
    Ok(())
}
