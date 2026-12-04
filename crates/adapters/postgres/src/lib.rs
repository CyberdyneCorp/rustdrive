//! PostgreSQL adapter: connection pool, embedded migrations and the readiness probe.
//!
//! Repositories, the job queue, the outbox and the audit chain land here from phase 1 on.

use std::collections::BTreeSet;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::{HealthProbe, ProbeError};
use sqlx::PgPool;
use sqlx::migrate::Migrator;
use sqlx::postgres::PgPoolOptions;

/// Migrations from `migrations/`, embedded in the binary.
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

/// The connection pool, shared by every role in the process.
#[derive(Debug, Clone)]
pub struct Database {
    pool: PgPool,
}

impl Database {
    /// Builds a lazy pool: no connection is made until first use, so the process can start and
    /// report `database` as failing on `/readyz` instead of crashing.
    pub fn connect_lazy(settings: &DbSettings) -> Result<Self, DbError> {
        let pool = PgPoolOptions::new()
            .max_connections(settings.max_connections)
            .acquire_timeout(Duration::from_secs(3))
            .connect_lazy(&settings.url)
            .map_err(|e| DbError::Connect(redact(&e)))?;
        Ok(Self { pool })
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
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

/// sqlx errors can echo the connection string; keep only the error kind.
fn redact(err: &sqlx::Error) -> String {
    match err {
        sqlx::Error::Database(db) => format!("database error {}", db.code().unwrap_or_default()),
        sqlx::Error::Io(io) => format!("i/o error: {}", io.kind()),
        sqlx::Error::PoolTimedOut => "pool timed out".into(),
        sqlx::Error::Configuration(_) => "invalid database configuration".into(),
        other => format!("{}", ErrorKind(other)),
    }
}

struct ErrorKind<'a>(&'a sqlx::Error);

impl std::fmt::Display for ErrorKind<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = self.0.to_string();
        // Strip anything that looks like a URL with credentials.
        if text.contains("://") {
            f.write_str("database error")
        } else {
            f.write_str(&text)
        }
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
