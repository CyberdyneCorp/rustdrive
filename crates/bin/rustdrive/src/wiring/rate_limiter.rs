//! Rate limits on anonymous actions (design D-2.6): one window per key in the catalog (phase 8,
//! decision T3), shared by every node of every shard.

use std::sync::Arc;

use rustdrive_application::ports::RateLimiter;
use rustdrive_postgres::PgRateLimiter;
use rustdrive_postgres::catalog::CatalogDb;

/// The limiter over `catalog`: the process's catalog pool (`NodeShards::catalog_db`).
pub fn rate_limiter(catalog: &CatalogDb) -> Arc<dyn RateLimiter> {
    Arc::new(PgRateLimiter::on_catalog(catalog))
}
