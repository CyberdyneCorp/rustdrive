//! The catalog's connection pool, its migrations and its readiness probe (decisions T2, T13).
//!
//! The pool pins `search_path` to [`CATALOG_SCHEMA`], so every catalog table, function and the
//! catalog's own `_sqlx_migrations` live in that schema. In single-database mode the schema
//! sits in shard `s0`'s database next to the shard's tables, and the two migration sets never
//! see each other's history.

use std::collections::BTreeSet;
use std::str::FromStr;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::{HealthProbe, ProbeError};
use sqlx::PgPool;
use sqlx::migrate::Migrator;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

use crate::db::{Database, DbError, DbSettings, SchemaStatus};
use crate::error::redact;

/// The schema every catalog object lives in.
pub const CATALOG_SCHEMA: &str = "rustdrive_catalog";

/// Migrations from `migrations-catalog/` (1150–1189, phase 9 1240–1289), embedded in the
/// binary. Forward-only, like the shard migrations; their numbers never overlap the shards'
/// (T13).
pub static CATALOG_MIGRATOR: Migrator = sqlx::migrate!("../../../migrations-catalog");

/// The catalog's connection pool.
#[derive(Debug, Clone)]
pub struct CatalogDb {
    pool: PgPool,
}

impl CatalogDb {
    /// Builds a lazy pool on `settings.url` with `search_path` set to [`CATALOG_SCHEMA`]: no
    /// connection is made until first use, so readiness reports a catalog outage instead of the
    /// process failing to start.
    pub fn connect_lazy(settings: &DbSettings) -> Result<Self, DbError> {
        let options = PgConnectOptions::from_str(&settings.url)
            .map_err(|e| DbError::Connect(redact(&e)))?
            .options([("search_path", CATALOG_SCHEMA)]);
        let pool = PgPoolOptions::new()
            .max_connections(settings.max_connections)
            .acquire_timeout(Duration::from_secs(3))
            .connect_lazy_with(options);
        Ok(Self { pool })
    }

    /// The catalog of a single-database installation: schema [`CATALOG_SCHEMA`] inside `db`'s
    /// database, on a lazy pool of its own with `db`'s connection settings and size.
    pub fn within(db: &Database) -> Self {
        let options = PgConnectOptions::clone(&db.pool().connect_options())
            .options([("search_path", CATALOG_SCHEMA)]);
        let pool = PgPoolOptions::new()
            .max_connections(db.pool().options().get_max_connections())
            .acquire_timeout(Duration::from_secs(3))
            .connect_lazy_with(options);
        Self { pool }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Creates the schema if needed and applies pending catalog migrations in order. Running it
    /// again applies nothing. Returns the versions it applied.
    pub async fn migrate(&self) -> Result<Vec<i64>, DbError> {
        // `CATALOG_SCHEMA` is a constant identifier, so interpolating it is safe.
        let create = format!("CREATE SCHEMA IF NOT EXISTS {CATALOG_SCHEMA}");
        sqlx::query(sqlx::AssertSqlSafe(create))
            .execute(&self.pool)
            .await
            .map_err(|e| DbError::Migrate(redact(&e)))?;
        let before = self.status().await?;
        CATALOG_MIGRATOR
            .run(&self.pool)
            .await
            .map_err(|e| DbError::Migrate(e.to_string()))?;
        Ok(before.pending)
    }

    /// Compares the catalog's applied migrations with the ones embedded in this binary.
    pub async fn status(&self) -> Result<SchemaStatus, DbError> {
        let table: Option<String> = sqlx::query_scalar("SELECT to_regclass($1)::text")
            .bind(format!("{CATALOG_SCHEMA}._sqlx_migrations"))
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
        let pending = CATALOG_MIGRATOR
            .iter()
            .map(|m| m.version)
            .filter(|v| !applied.contains(v))
            .collect();
        Ok(SchemaStatus { applied, pending })
    }
}

#[async_trait]
impl HealthProbe for CatalogDb {
    fn name(&self) -> &'static str {
        "catalog"
    }

    /// Ready when the catalog answers and its schema matches this binary's catalog migrations.
    async fn check(&self) -> Result<(), ProbeError> {
        let status = self.status().await.map_err(|e| ProbeError(e.to_string()))?;
        if status.is_current() {
            Ok(())
        } else {
            Err(ProbeError(format!(
                "catalog schema behind: pending migrations {:?}; run `rustdrive migrate`",
                status.pending
            )))
        }
    }
}
