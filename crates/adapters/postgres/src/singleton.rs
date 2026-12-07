//! `SingletonLock` through session-level Postgres advisory locks (task 9.2).
//!
//! A held singleton keeps one pooled connection checked out: the lock lives exactly as long as
//! that database session. [`PgSingletonGuard::release`] unlocks and returns the connection to
//! the pool; dropping the guard without releasing closes the connection instead, so a lock can
//! never leak into a connection another task later borrows from the pool.
//!
//! Takeover within 30 s (phase 7, S3b and S3c):
//! - The lock session sets short server-side TCP keepalives and a TCP user timeout
//!   ([`TCP_SETTINGS`]), so Postgres ends the session of a holder that vanished without closing
//!   its connection (power loss, partition) within about 20 s instead of the OS defaults of
//!   about two hours (idle) or about 15 minutes (data in flight), and the lock goes with it.
//! - [`PgSingletonLock::with_pool`] puts the locks on a dedicated pool, so held locks never use
//!   up the work pool and a busy work pool never delays a takeover.
//! - [`PgSingletonGuard::still_held`] gives up after [`STILL_HELD_TIMEOUT`]: a holder whose
//!   connection hangs counts the lock as lost and closes the session.

use std::time::Duration;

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

/// Server-side TCP settings of a lock session, which together end a vanished holder's session
/// after about 20 s:
/// - keepalives: first probe after 5 s idle, then every 5 s, and the session ends after 3
///   unanswered probes;
/// - `tcp_user_timeout` (20 s): Linux sends no keepalive probes while data to the peer is
///   unacknowledged (a reply or notification sent just before a partition) and retransmits it
///   for about 15 minutes (`tcp_retries2`) instead; the user timeout bounds that, and Postgres
///   ignores it on systems without `TCP_USER_TIMEOUT`.
pub(crate) const TCP_SETTINGS: &str = "SET tcp_keepalives_idle = 5; \
     SET tcp_keepalives_interval = 5; \
     SET tcp_keepalives_count = 3; \
     SET tcp_user_timeout = 20000";

/// How long `still_held` waits for the database before counting the lock as lost.
pub(crate) const STILL_HELD_TIMEOUT: Duration = Duration::from_secs(5);

/// Singleton locks on the shared pool, or on a dedicated one.
#[derive(Debug, Clone)]
pub struct PgSingletonLock {
    pool: PgPool,
}

impl PgSingletonLock {
    pub fn new(db: &Database) -> Self {
        Self::with_pool(db.pool().clone())
    }

    /// Locks on their own pool (`database.lock_connections`): each held lock keeps one of its
    /// connections, so size it to at least the number of singletons plus two.
    pub fn with_pool(pool: PgPool) -> Self {
        Self { pool }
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
        // From here on, dropping the guard (also on error) closes the session and the lock.
        let mut guard = PgSingletonGuard {
            name: name.to_owned(),
            key,
            conn: Some(conn),
        };
        if let Some(conn) = guard.conn.as_mut() {
            sqlx::raw_sql(TCP_SETTINGS)
                .execute(&mut **conn)
                .await
                .map_err(db_err)?;
        }
        Ok(Some(Box::new(guard)))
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
        let held = tokio::time::timeout(
            STILL_HELD_TIMEOUT,
            sqlx::query_scalar!(
                r#"SELECT EXISTS (
                   SELECT 1 FROM pg_locks
                   WHERE locktype = 'advisory' AND granted AND pid = pg_backend_pid()
                     AND classid::int8 = $1 AND objid::int8 = $2 AND objsubid = 2
               ) AS "held!""#,
                i64::from(SINGLETON_NAMESPACE),
                i64::from(self.key),
            )
            .fetch_one(&mut **conn),
        )
        .await;
        // A timed-out query leaves the connection mid-protocol: the caller drops the guard,
        // which closes the session.
        matches!(held, Ok(Ok(true)))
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
