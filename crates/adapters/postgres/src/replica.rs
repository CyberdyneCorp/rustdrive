//! Read replicas (phase 7, decision S7): the optional replica pool behind
//! [`UnitOfWork::begin_read`], and the primary's WAL position behind the
//! `X-Rustdrive-Consistency` token.
//!
//! - [`ReadConsistency::Primary`] reads the primary.
//! - [`ReadConsistency::Eventual`] reads the replica, however far behind it is.
//! - [`ReadConsistency::AtLeast`] reads the replica once `pg_last_wal_replay_lsn()` has reached
//!   the token, checking every [`POLL_INTERVAL`] for up to `database.replica_max_wait_ms`, and the
//!   primary after that. A server that is not in recovery reports no replay position and is
//!   never taken as caught up.
//!
//! A replica that cannot be reached is skipped: the read goes to the primary and a warning is
//! logged. Either way the request's later reads go straight to the primary
//! ([`consistency::note_replica_skipped`]), so one listing waits at most once. Replica sessions are read-only (`default_transaction_read_only`), so a write sent to
//! one fails even on a server that would accept it. Each read counts in
//! `rustdrive_replica_reads_total{target}`.
//!
//! [`UnitOfWork::begin_read`]: rustdrive_application::UnitOfWork::begin_read

use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::consistency;
use rustdrive_application::ports::WalPositions;
use rustdrive_application::{
    AppError, PrimaryRead, ReadConsistency, ReadTarget, ReadTx, Tx, UnitOfWork, WalPosition,
};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{PgPool, Postgres, Transaction};
use tokio::time::Instant;

use crate::db::{DbError, DbSettings};
use crate::error::{db_err, redact};
use crate::tx::{PgTx, PgUnitOfWork};

/// How often a read waiting for the replica checks its replay position.
pub const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// How long a read waits for a replica connection before it reads the primary instead.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(1);

/// The counter of read transactions, by the database that served them.
const READS_METRIC: &str = "rustdrive_replica_reads_total";

/// A connection pool to a streaming replica (`database.replica_url`).
#[derive(Debug, Clone)]
pub struct ReplicaPool {
    pool: PgPool,
    max_wait: Duration,
}

impl ReplicaPool {
    /// A lazy pool, like [`crate::Database::connect_lazy`]: a replica that is down does not stop
    /// the process. `max_wait` is `database.replica_max_wait_ms`.
    pub fn connect_lazy(settings: &DbSettings, max_wait: Duration) -> Result<Self, DbError> {
        let options: PgConnectOptions = settings
            .url
            .parse()
            .map_err(|e| DbError::Connect(redact(&e)))?;
        let options = options
            .application_name("rustdrive-replica")
            .options([("default_transaction_read_only", "on")]);
        let pool = PgPoolOptions::new()
            .max_connections(settings.max_connections)
            .acquire_timeout(ACQUIRE_TIMEOUT)
            .connect_lazy_with(options);
        Ok(Self { pool, max_wait })
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// A transaction on the replica at `consistency`, or `None` when the read belongs on the
    /// primary. When the replica cannot serve it, the request's later reads skip it too.
    async fn begin(&self, consistency: ReadConsistency) -> Option<Transaction<'static, Postgres>> {
        let found = match consistency {
            ReadConsistency::Primary => return None,
            ReadConsistency::Eventual => self.pool.begin().await.map(Some),
            ReadConsistency::AtLeast(position) => self.begin_caught_up(position).await,
        };
        let tx = found.unwrap_or_else(|err| {
            tracing::warn!(error = %redact(&err), "replica unavailable; reading the primary");
            None
        });
        if tx.is_none() {
            consistency::note_replica_skipped();
        }
        tx
    }

    /// A transaction on the replica once it has replayed `position`; `None` if it has not
    /// within the wait. Each statement of a READ COMMITTED transaction sees what was replayed
    /// when it started, so the reads after the check see the caller's write.
    async fn begin_caught_up(
        &self,
        position: WalPosition,
    ) -> Result<Option<Transaction<'static, Postgres>>, sqlx::Error> {
        let deadline = Instant::now() + self.max_wait;
        let mut tx = self.pool.begin().await?;
        loop {
            if replayed(&mut tx, position).await? {
                return Ok(Some(tx));
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            tokio::time::sleep(POLL_INTERVAL.min(deadline - now)).await;
        }
    }
}

/// Whether the server has replayed the WAL up to `position`.
async fn replayed(
    tx: &mut Transaction<'static, Postgres>,
    position: WalPosition,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT COALESCE(pg_last_wal_replay_lsn() >= $1::text::pg_lsn, false)")
        .bind(position.to_string())
        .fetch_one(&mut **tx)
        .await
}

/// [`UnitOfWork::begin_read`] of a [`PgUnitOfWork`] with a replica pool.
pub(crate) async fn begin_read(
    uow: &PgUnitOfWork,
    replica: &ReplicaPool,
    consistency: ReadConsistency,
) -> Result<Box<dyn ReadTx>, AppError> {
    let read: Box<dyn ReadTx> = match replica.begin(consistency).await {
        Some(tx) => Box::new(ReplicaRead {
            tx: PgTx::read_only(tx),
        }),
        None => Box::new(PrimaryRead::new(uow.begin().await?)),
    };
    metrics::counter!(READS_METRIC, "target" => read.target().as_str()).increment(1);
    Ok(read)
}

/// A read transaction on the replica.
struct ReplicaRead {
    tx: PgTx,
}

#[async_trait]
impl ReadTx for ReplicaRead {
    fn repos(&mut self) -> &mut dyn Tx {
        &mut self.tx
    }

    fn target(&self) -> ReadTarget {
        ReadTarget::Replica
    }

    async fn finish(self: Box<Self>) -> Result<(), AppError> {
        Box::new(self.tx).rollback().await
    }
}

/// The primary's WAL insert position (`pg_current_wal_insert_lsn()`).
#[derive(Debug, Clone)]
pub struct PgWalPositions {
    pool: PgPool,
}

impl PgWalPositions {
    pub fn new(db: &crate::Database) -> Self {
        Self {
            pool: db.pool().clone(),
        }
    }
}

#[async_trait]
impl WalPositions for PgWalPositions {
    async fn current(&self) -> Result<WalPosition, AppError> {
        let text: String = sqlx::query_scalar("SELECT pg_current_wal_insert_lsn()::text")
            .fetch_one(&self.pool)
            .await
            .map_err(db_err)?;
        text.parse()
            .map_err(|_| AppError::internal(format!("unexpected WAL position {text:?}")))
    }
}
