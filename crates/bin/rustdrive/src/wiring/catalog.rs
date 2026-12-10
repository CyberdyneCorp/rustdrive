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

/// The `catalog` readiness probe of a single-shard node whose catalog has a database of its
/// own (`database.catalog.url`), over the process's pool `catalog`; `None` in the
/// single-database form, where the `database` probe reaches the same database. A node with
/// several shards probes the catalog with them (`NodeShards::probes`, T13).
pub fn probe(config: &Config, catalog: &CatalogDb) -> Option<Arc<dyn HealthProbe>> {
    config.database.catalog_connection().url.as_ref()?;
    Some(Arc::new(catalog.clone()))
}

/// At startup, like the shards' schema check: refuses to start on a catalog behind this binary
/// (`serve --migrate` migrates it with the shards instead). An unreachable catalog does not
/// stop startup.
#[allow(
    clippy::cognitive_complexity,
    reason = "clippy counts expanded tracing macros; SonarSource cognitive complexity is 2"
)]
pub async fn check(catalog: &CatalogDb) -> anyhow::Result<()> {
    let status = match catalog.status().await {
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
