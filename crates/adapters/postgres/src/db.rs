//! Connection pool, embedded migrations and the readiness probe.

use std::collections::BTreeSet;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::{HealthProbe, ProbeError};
use sqlx::PgPool;
use sqlx::migrate::Migrator;
use sqlx::postgres::PgPoolOptions;

use crate::error::redact;
use crate::replica::ReplicaPool;

/// Migrations from `migrations/`, embedded in the binary. Forward-only (decision A2): a merged
/// migration is never edited, and a second run applies nothing.
pub static MIGRATOR: Migrator = sqlx::migrate!("../../../migrations");

/// Connection settings.
#[derive(Clone)]
pub struct DbSettings {
    pub url: String,
    pub max_connections: u32,
}

impl std::fmt::Debug for DbSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbSettings")
            .field("url", &"[redacted]")
            .field("max_connections", &self.max_connections)
            .finish()
    }
}

/// Database errors, with no connection string in their messages.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("cannot reach the database: {0}")]
    Connect(String),
    #[error("migration failed: {0}")]
    Migrate(String),
    #[error("query failed: {0}")]
    Query(String),
}

/// Applied and pending migrations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaStatus {
    pub applied: BTreeSet<i64>,
    pub pending: Vec<i64>,
}

impl SchemaStatus {
    pub fn is_current(&self) -> bool {
        self.pending.is_empty()
    }
}

/// Called once for every new connection, after the pool's own connect checks.
pub(crate) type ConnectHook = std::sync::Arc<dyn Fn() + Send + Sync>;

/// The pool every shard database uses: size, acquire timeout and connect checks. It is the
/// only place that sets `after_connect` (sqlx keeps one per pool): a connect check belongs
/// here and runs before `on_connect`, so the test-only counted pool keeps it.
pub(crate) fn pool_options(
    settings: &DbSettings,
    on_connect: Option<ConnectHook>,
) -> PgPoolOptions {
    let options = PgPoolOptions::new()
        .max_connections(settings.max_connections)
        .acquire_timeout(Duration::from_secs(3));
    match on_connect {
        None => options,
        Some(hook) => options.after_connect(move |_, _| {
            hook();
            Box::pin(async { Ok(()) })
        }),
    }
}

/// The connection pool, shared by every role in the process, and the optional replica pool of
/// read transactions (phase 7, decision S7).
#[derive(Debug, Clone)]
pub struct Database {
    pool: PgPool,
    replica: Option<ReplicaPool>,
}

impl Database {
    /// Builds a lazy pool: no connection is made until first use, so the process can start and
    /// report `database` as failing on `/readyz` instead of crashing.
    pub fn connect_lazy(settings: &DbSettings) -> Result<Self, DbError> {
        let pool = pool_options(settings, None)
            .connect_lazy(&settings.url)
            .map_err(|e| DbError::Connect(redact(&e)))?;
        Ok(Self {
            pool,
            replica: None,
        })
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// A database over a pool built elsewhere: the acquisition probe's counted pool
    /// (`testing::acquire_probe`).
    #[cfg(feature = "testing")]
    pub(crate) fn from_pool(pool: PgPool) -> Self {
        Self {
            pool,
            replica: None,
        }
    }

    /// Serves read transactions from `replica` (`database.replica_url`).
    #[must_use]
    pub fn with_replica(mut self, replica: ReplicaPool) -> Self {
        self.replica = Some(replica);
        self
    }

    /// The replica pool, when one is configured.
    pub fn replica(&self) -> Option<&ReplicaPool> {
        self.replica.as_ref()
    }

    /// Sets `rustdrive_db_pool_connections{pool,state}` for this pool, named `pool`
    /// (`primary` or `lock`; phase 7, S12). The metrics scrape calls it.
    pub fn record_pool_metrics(&self, pool: &'static str) {
        let (size, idle) = (self.pool.size(), self.pool.num_idle());
        rustdrive_application::metrics::record_pool(pool, size, idle);
    }

    /// Applies pending migrations in order. Running it again applies nothing.
    pub async fn migrate(&self) -> Result<Vec<i64>, DbError> {
        let before = self.status().await?;
        MIGRATOR
            .run(&self.pool)
            .await
            .map_err(|e| DbError::Migrate(e.to_string()))?;
        Ok(before.pending)
    }

    /// Compares applied migrations with the ones embedded in this binary.
    pub async fn status(&self) -> Result<SchemaStatus, DbError> {
        let table: Option<String> =
            sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations')::text")
                .fetch_one(&self.pool)
                .await
                .map_err(|e| DbError::Query(redact(&e)))?;
        let applied: BTreeSet<i64> = if table.is_some() {
            sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE success")
                .fetch_all(&self.pool)
                .await
                .map_err(|e| DbError::Query(redact(&e)))?
                .into_iter()
                .collect()
        } else {
            BTreeSet::new()
        };
        let pending = MIGRATOR
            .iter()
            .map(|m| m.version)
            .filter(|v| !applied.contains(v))
            .collect();
        Ok(SchemaStatus { applied, pending })
    }
}

#[async_trait]
impl HealthProbe for Database {
    fn name(&self) -> &'static str {
        "database"
    }

    /// Ready when the database answers and its schema matches this binary's migrations.
    async fn check(&self) -> Result<(), ProbeError> {
        let status = self.status().await.map_err(|e| ProbeError(e.to_string()))?;
        if status.is_current() {
            Ok(())
        } else {
            Err(ProbeError(format!(
                "schema behind: pending migrations {:?}; run `rustdrive migrate`",
                status.pending
            )))
        }
    }
}
