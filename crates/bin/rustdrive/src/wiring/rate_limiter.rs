//! Rate limits on anonymous actions (design D-2.6): one window per key in the catalog (phase 8,
//! decision T3), shared by every node of every shard.

use std::sync::Arc;

use rustdrive_application::ports::RateLimiter;
use rustdrive_postgres::catalog::CatalogDb;
use rustdrive_postgres::{Database, PgRateLimiter};

use crate::config::Config;

/// The limiter over `catalog`: the process's catalog pool (`NodeShards::catalog_db`).
pub fn rate_limiter(catalog: &CatalogDb) -> Arc<dyn RateLimiter> {
    Arc::new(PgRateLimiter::on_catalog(catalog))
}

/// The catalog of ports wired over `db` alone (the post-commit job's services): the configured
/// catalog, or, without database settings (wiring tests), the catalog schema inside `db`.
pub fn catalog_of(config: &Config, db: &Database) -> anyhow::Result<CatalogDb> {
    if config.database.is_configured() {
        super::catalog::catalog(config)
    } else {
        Ok(CatalogDb::within(db))
    }
}
