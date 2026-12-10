//! Rate limits on anonymous actions (design D-2.6): one window per key in the catalog (phase 8,
//! decision T3), shared by every node of every shard.

use std::sync::Arc;

use rustdrive_application::ports::RateLimiter;
use rustdrive_postgres::catalog::CatalogDb;
use rustdrive_postgres::{Database, PgRateLimiter};

use crate::config::Config;

/// The limiter over the configured catalog. Ports wired over a given pool without database
/// settings (wiring tests) use the catalog schema inside `db`.
pub fn rate_limiter(config: &Config, db: &Database) -> anyhow::Result<Arc<dyn RateLimiter>> {
    let catalog = if config.database.is_configured() {
        super::catalog::catalog(config)?
    } else {
        CatalogDb::within(db)
    };
    Ok(Arc::new(PgRateLimiter::on_catalog(&catalog)))
}
