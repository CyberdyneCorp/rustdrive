//! `SingletonLock` through session-level Postgres advisory locks (task 9.2).
//!
//! A held singleton keeps one pooled connection checked out: the lock lives exactly as long as
//! that database session. [`PgSingletonGuard::release`] unlocks and returns the connection to
//! the pool; dropping the guard without releasing closes the connection instead, so a lock can
//! never leak into a connection another task later borrows from the pool.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::SingletonLock;
use rustdrive_application::ports::singleton_lock::SingletonGuard;
use sqlx::pool::PoolConnection;
use sqlx::{PgPool, Postgres};

use crate::Database;
use crate::error::db_err;

/// Advisory-lock namespaces (the first key of the two-key form), so rustdrive's locks never
/// collide with each other's key space or with other applications sharing the database.
pub(crate) const SINGLETON_NAMESPACE: i32 = 0x5244_0001;
pub(crate) const JOB_KIND_NAMESPACE: i32 = 0x5244_0002;

/// A stable, non-negative 31-bit key for `name` (FNV-1a). Non-negative so it reads back
/// unchanged from `pg_locks.objid`, which is an `oid`.
pub(crate) fn lock_key(name: &str) -> i32 {
    let hash = name.bytes().fold(0x811c_9dc5_u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    });
    i32::try_from(hash & 0x7fff_ffff).unwrap_or_default()
}

/// Singleton locks on the shared pool.
#[derive(Debug, Clone)]
pub struct PgSingletonLock {
    pool: PgPool,
}

impl PgSingletonLock {
    pub fn new(db: &Database) -> Self {
        Self {
            pool: db.pool().clone(),
        }
    }
}

#[async_trait]
impl SingletonLock for PgSingletonLock {
    async fn try_acquire(&self, name: &str) -> Result<Option<Box<dyn SingletonGuard>>, AppError> {
        let mut conn = self.pool.acquire().await.map_err(db_err)?;
        let key = lock_key(name);
        let acquired = sqlx::query_scalar!(
            r#"SELECT pg_try_advisory_lock($1, $2) AS "acquired!""#,
            SINGLETON_NAMESPACE,
            key,
        )
        .fetch_one(&mut *conn)
        .await
        .map_err(db_err)?;
        if !acquired {
            return Ok(None);
        }
        Ok(Some(Box::new(PgSingletonGuard {
            name: name.to_owned(),
            key,
            conn: Some(conn),
        })))
    }
}

/// The session holding one singleton's advisory lock.
pub struct PgSingletonGuard {
    name: String,
    key: i32,
    /// `None` only after `release`.
    conn: Option<PoolConnection<Postgres>>,
}

impl std::fmt::Debug for PgSingletonGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgSingletonGuard")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl Drop for PgSingletonGuard {
    fn drop(&mut self) {
        // Not released: end the session so Postgres drops the lock with it.
        if let Some(conn) = self.conn.as_mut() {
            conn.close_on_drop();
        }
    }
}

#[async_trait]
impl SingletonGuard for PgSingletonGuard {
    async fn still_held(&mut self) -> bool {
        let Some(conn) = self.conn.as_mut() else {
            return false;
        };
        let held = sqlx::query_scalar!(
            r#"SELECT EXISTS (
                   SELECT 1 FROM pg_locks
                   WHERE locktype = 'advisory' AND granted AND pid = pg_backend_pid()
                     AND classid::int8 = $1 AND objid::int8 = $2 AND objsubid = 2
               ) AS "held!""#,
            i64::from(SINGLETON_NAMESPACE),
            i64::from(self.key),
        )
        .fetch_one(&mut **conn)
        .await;
        held.unwrap_or(false)
    }

    async fn release(mut self: Box<Self>) -> Result<(), AppError> {
        let Some(mut conn) = self.conn.take() else {
            return Ok(());
        };
        let unlocked = sqlx::query_scalar!(
            r#"SELECT pg_advisory_unlock($1, $2) AS "unlocked!""#,
            SINGLETON_NAMESPACE,
            self.key,
        )
        .fetch_one(&mut *conn)
        .await;
        if let Err(err) = unlocked {
            // The session may still hold the lock: never hand it back to the pool.
            conn.close_on_drop();
            return Err(db_err(err));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_keys_are_stable_and_non_negative() {
        assert_eq!(lock_key("trash.purge"), lock_key("trash.purge"));
        assert_ne!(lock_key("trash.purge"), lock_key("upload.expiry"));
        for name in ["", "a", "audit.writer", "\u{1F600}"] {
            assert!(lock_key(name) >= 0, "{name}");
        }
    }
}
