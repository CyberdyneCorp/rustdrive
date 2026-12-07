//! Read replicas and consistency tokens (phase 7, decision S7).
//!
//! Placeholder (W1-CORE): no replica pool is attached, so `UnitOfWork::begin_read` runs on the
//! primary, and the api role's consistency layer passes requests through unchanged. W2-REPLICA
//! fills both functions from `database.replica_url` and `database.replica_max_wait_ms`.

use rustdrive_postgres::Database;

use crate::config::Config;

/// The database with its replica pool, when `database.replica_url` is set.
#[allow(
    clippy::unnecessary_wraps,
    reason = "the replica pool's connection settings can fail"
)]
pub fn attach(db: Database, _config: &Config) -> anyhow::Result<Database> {
    Ok(db)
}

/// The api role's router with the `X-Rustdrive-Consistency` layer (one line in
/// `runtime::run_api`).
pub fn consistency_layer<R>(router: R, _config: &Config) -> R {
    router
}
