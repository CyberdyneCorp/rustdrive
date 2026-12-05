//! Rate limits on anonymous actions (design D-2.6): one window per key in Postgres, shared by
//! every api node.

use std::sync::Arc;

use rustdrive_application::ports::RateLimiter;
use rustdrive_postgres::{Database, PgRateLimiter};

pub fn rate_limiter(db: &Database) -> Arc<dyn RateLimiter> {
    Arc::new(PgRateLimiter::new(db))
}
