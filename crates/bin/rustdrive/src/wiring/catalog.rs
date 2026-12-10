//! The catalog database (phase 8, decisions T2, T3, T13): its pool, its readiness on a
//! single-shard node, and its schema check at startup (`rustdrive migrate` and
//! `serve --migrate` migrate it with the shards: `postgres::migrate_all`).
//!
//! The installation-wide state lives there: the rate-limit windows (`wiring/rate_limiter.rs`)
//! and the IPFS worker heartbeats (`wiring/ipfs_node.rs`). Without `database.catalog.url` the
//! catalog schema lives in shard `s0`'s database (the single-database form); with it, the
//! catalog is a readiness dependency of every role that reaches a database.

use std::sync::Arc;

use anyhow::bail;
use rustdrive_application::HealthProbe;
use rustdrive_postgres::catalog::CatalogDb;

use crate::config::Config;

/// The catalog's lazy pool: `database.catalog.url`, else shard `s0`'s database
/// ([`super::postgres::catalog`]).
pub fn catalog(config: &Config) -> anyhow::Result<CatalogDb> {
    super::postgres::catalog(config)
}

/// The `catalog` readiness probe when the catalog has a database of its own
/// (`database.catalog.url`); `None` in the single-database form, where the `database` probe
/// reaches the same database. Per-shard readiness (W2-RUNTIME, T13) replaces it.
pub fn probe(config: &Config) -> anyhow::Result<Option<Arc<dyn HealthProbe>>> {
    if config.database.catalog_connection().url.is_none() {
        return Ok(None);
    }
    Ok(Some(Arc::new(catalog(config)?)))
}

/// At startup, like the shards' schema check: refuses to start on a catalog behind this binary
/// (`serve --migrate` migrates it with the shards instead). An unreachable catalog does not
/// stop startup.
#[allow(
    clippy::cognitive_complexity,
    reason = "clippy counts expanded tracing macros; SonarSource cognitive complexity is 2"
)]
pub async fn check(config: &Config) -> anyhow::Result<()> {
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
