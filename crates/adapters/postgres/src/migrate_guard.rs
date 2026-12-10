//! The DDL lockout of online moves (phase 9, decision L9, task 5.1).
//!
//! Logical replication does not replicate DDL, so a shard taking part in an online move must
//! not change its schema. [`migrate_shard`] holds the shard's schema lock (the session advisory
//! lock [`SCHEMA_LOCK`], exclusive) for the whole run, and refuses with
//! [`GuardError::OnlineMoves`], naming each move, while the shard has a `move_replication` row
//! and a migration to apply. A shard whose schema is current is not refused, so a node's
//! `serve --migrate-on-start` keeps starting while its shard takes part in a move.
//! A move's `preparing` writes those rows under the same lock, shared and transaction-scoped
//! (`moves/logical/subscription.rs`), so it waits for a running migration, and a migration
//! started meanwhile waits for the record's transaction and then sees the row: a move and a
//! migration never overlap.
//!
//! The lock lives on a connection taken out of the pool, which is closed at the end: an error
//! anywhere releases the lock with the session. sqlx runs the migrations on the pool, under
//! its own migration lock as well.

use std::fmt;

use sqlx::{Connection, PgConnection};
use uuid::Uuid;

use crate::Database;
use crate::db::DbError;
use crate::error::redact;

/// The schema lock's two keys, `0x5244_0006` and 0.
pub const SCHEMA_LOCK: (i32, i32) = (0x5244_0006, 0);

/// One `move_replication` row: this shard's part in an online move.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnlineMoveRecord {
    pub move_id: Uuid,
    pub tenant: Uuid,
    /// `source` or `destination`.
    pub role: String,
}

impl fmt::Display for OnlineMoveRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "move {} (tenant {}, {})",
            self.move_id, self.tenant, self.role
        )
    }
}

/// Why a guarded migration did not run.
#[derive(Debug, thiserror::Error)]
pub enum GuardError {
    /// The shard takes part in online moves; nothing was migrated.
    #[error(
        "the shard takes part in online moves ({}); let them finish, or run `rustdrive migrate \
         --abort-online-moves` to abort them first",
        list(.0)
    )]
    OnlineMoves(Vec<OnlineMoveRecord>),
    #[error(transparent)]
    Db(#[from] DbError),
}

fn list(records: &[OnlineMoveRecord]) -> String {
    let named: Vec<String> = records.iter().map(ToString::to_string).collect();
    named.join(", ")
}

/// Migrates `db` under the schema lock unless it records online moves. Returns the versions
/// that were pending, as [`Database::migrate`] does. The lock is held by a connection of its
/// own (detached from the pool, so the pool still has its connections for the migration).
pub async fn migrate_shard(db: &Database) -> Result<Vec<i64>, GuardError> {
    let mut conn = db
        .pool()
        .acquire()
        .await
        .map_err(|e| DbError::Connect(redact(&e)))?
        .detach();
    let outcome = migrate_locked(db, &mut conn).await;
    // Closing the session releases the lock; a failed close drops the socket all the same.
    let _ = conn.close().await;
    outcome
}

/// Takes the schema lock on `conn`, then migrates `db` unless it is current or records moves.
async fn migrate_locked(db: &Database, conn: &mut PgConnection) -> Result<Vec<i64>, GuardError> {
    sqlx::query("SELECT pg_advisory_lock($1, $2)")
        .bind(SCHEMA_LOCK.0)
        .bind(SCHEMA_LOCK.1)
        .execute(&mut *conn)
        .await
        .map_err(|e| query_err(&e))?;
    if db.status().await?.is_current() {
        return Ok(Vec::new());
    }
    let moves = online_moves(conn).await?;
    if !moves.is_empty() {
        return Err(GuardError::OnlineMoves(moves));
    }
    Ok(db.migrate().await?)
}

/// The shard's `move_replication` rows, by move ID; none before migration 1200.
pub async fn online_moves(conn: &mut PgConnection) -> Result<Vec<OnlineMoveRecord>, DbError> {
    let table: Option<String> = sqlx::query_scalar("SELECT to_regclass('move_replication')::text")
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| query_err(&e))?;
    if table.is_none() {
        return Ok(Vec::new());
    }
    let rows: Vec<(Uuid, Uuid, String)> =
        sqlx::query_as("SELECT move_id, tenant_id, role FROM move_replication ORDER BY move_id")
            .fetch_all(&mut *conn)
            .await
            .map_err(|e| query_err(&e))?;
    Ok(rows
        .into_iter()
        .map(|(move_id, tenant, role)| OnlineMoveRecord {
            move_id,
            tenant,
            role,
        })
        .collect())
}

fn query_err(e: &sqlx::Error) -> DbError {
    DbError::Query(redact(e))
}
