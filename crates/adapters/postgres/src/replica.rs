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
//! The wait holds no connection between checks: each check borrows one from the pool and
//! returns it unless the replica has caught up, so tokens far ahead (a client may send any)
//! cannot pin the pool.
//!
//! A replica that cannot be reached is skipped: the read goes to the primary, a warning is
//! logged, and every read skips the replica for [`RETRY_AFTER`] before trying it again. A pool
//! that is only busy (connections open, all in use) sends that one read to the primary and marks
//! nothing. Either way the request's later reads go straight to the primary
//! ([`consistency::note_replica_skipped`]), so one listing waits at most once. Replica sessions
//! are read-only (`default_transaction_read_only`), so a write sent to one fails even on a server
//! that would accept it. Each read that may use the replica counts in
//! `rustdrive_replica_reads_total{target,shard}` by where it ran and the shard it read (phase 8,
//! T22: `s0` in the single-database form); reads that must use the primary
//! ([`ReadConsistency::Primary`]) are not counted, except the first read of a request whose
//! token is for another database (a moved tenant's earlier placement, phase 8 T10): the replica
//! could not serve it, so it counts as `target="primary"`
//! ([`consistency::take_refused_read`]).
//!
//! [`UnitOfWork::begin_read`]: rustdrive_application::UnitOfWork::begin_read

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::consistency;
use rustdrive_application::ports::WalPositions;
use rustdrive_application::{
    AppError, PrimaryRead, ReadConsistency, ReadTarget, ReadTx, Tx, UnitOfWork, WalPosition,
};
use rustdrive_domain::shard::ShardId;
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

/// How long reads skip a replica that could not be reached.
pub const RETRY_AFTER: Duration = Duration::from_secs(5);

/// The counter of read transactions, by the database that served them.
const READS_METRIC: &str = "rustdrive_replica_reads_total";

/// A connection pool to a streaming replica (`database.replica_url`).
#[derive(Debug, Clone)]
pub struct ReplicaPool {
    pool: PgPool,
    max_wait: Duration,
    /// Until when reads skip the replica after it could not be reached; shared by clones.
    down_until: Arc<Mutex<Option<Instant>>>,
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
        Ok(Self {
            pool,
            max_wait,
            down_until: Arc::default(),
        })
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// A transaction on the replica at `consistency`, or `None` when the read belongs on the
    /// primary. When the replica cannot serve it, the request's later reads skip it too.
    async fn begin(&self, consistency: ReadConsistency) -> Option<Transaction<'static, Postgres>> {
        let found = match consistency {
            ReadConsistency::Primary => return None,
            _ if self.is_down() => Ok(None),
            ReadConsistency::Eventual => self.pool.begin().await.map(Some),
            ReadConsistency::AtLeast(position) => self.begin_caught_up(position).await,
        };
        let tx = found.unwrap_or_else(|err| {
            self.unavailable(&err);
            None
        });
        if tx.is_none() {
            consistency::note_replica_skipped();
        }
        tx
    }

    /// Logs a failed replica read. A timeout while connections are open is a busy pool, not an
    /// unreachable replica, so the replica stays in use. Anything else skips it for
    /// [`RETRY_AFTER`]; an unreachable server also ends in a timeout, with no connection open.
    fn unavailable(&self, err: &sqlx::Error) {
        let busy = self.is_busy(err);
        tracing::warn!(error = %redact(err), busy, "replica not used; reading the primary");
        if !busy {
            *self.down() = Some(Instant::now() + RETRY_AFTER);
        }
    }

    /// A pool timeout while the pool has connections open: they are all in use.
    fn is_busy(&self, err: &sqlx::Error) -> bool {
        matches!(err, sqlx::Error::PoolTimedOut) && self.pool.size() > 0
    }

    fn is_down(&self) -> bool {
        self.down().is_some_and(|until| Instant::now() < until)
    }

    fn down(&self) -> std::sync::MutexGuard<'_, Option<Instant>> {
        self.down_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// A transaction on the replica once it has replayed `position`; `None` if it has not
    /// within the wait. Each check runs in a transaction that is kept only when the check
    /// passes, so a connection is held for a check, never across the sleep between two. The
    /// check runs on the connection that serves the reads (behind a load balancer over several
    /// standbys, they may differ), and each statement of a READ COMMITTED transaction sees what
    /// was replayed when it started, so the reads after it see the caller's write.
    async fn begin_caught_up(
        &self,
        position: WalPosition,
    ) -> Result<Option<Transaction<'static, Postgres>>, sqlx::Error> {
        let deadline = Instant::now() + self.max_wait;
        loop {
            let mut tx = self.pool.begin().await?;
            if replayed(&mut tx, position).await? {
                return Ok(Some(tx));
            }
            tx.rollback().await?;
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
    if consistency == ReadConsistency::Primary {
        let read = PrimaryRead::new(uow.begin().await?);
        count_refused(uow.shard(), &read);
        return Ok(Box::new(read));
    }
    let read = open_read(uow, replica, consistency).await?;
    count_read(uow.shard(), read.target());
    Ok(read)
}

/// [`begin_read`] without counting it, for a caller that may still move the read elsewhere
/// (the tenant gate sends a read the replica cannot serve to the primary) and counts it with
/// [`count_read`] where it is served. `consistency` is not `Primary`.
pub(crate) async fn open_read(
    uow: &PgUnitOfWork,
    replica: &ReplicaPool,
    consistency: ReadConsistency,
) -> Result<Box<dyn ReadTx>, AppError> {
    Ok(match replica.begin(consistency).await {
        Some(tx) => Box::new(ReplicaRead {
            tx: PgTx::read_only(tx),
        }),
        None => Box::new(PrimaryRead::new(uow.begin().await?)),
    })
}

/// Counts a read of `shard` that may use the replica in `rustdrive_replica_reads_total`, by
/// where it ran.
pub(crate) fn count_read(shard: &ShardId, target: ReadTarget) {
    reads(shard, target).increment(1);
}

fn reads(shard: &ShardId, target: ReadTarget) -> metrics::Counter {
    let shard = shard.as_str().to_owned();
    metrics::counter!(READS_METRIC, "target" => target.as_str(), "shard" => shard)
}

/// Exposes `rustdrive_replica_reads_total` of `shard` at zero for both targets, so a node's
/// first scrape lists every shard that has a replica (T22).
pub fn register_reads(shard: &ShardId) {
    for target in [ReadTarget::Replica, ReadTarget::Primary] {
        reads(shard, target).increment(0);
    }
}

/// Counts a primary read in `rustdrive_replica_reads_total` when it is the first the replica
/// refused because the request's token is from another placement
/// ([`consistency::take_refused_read`]).
pub(crate) fn count_refused(shard: &ShardId, read: &dyn ReadTx) {
    if consistency::take_refused_read() {
        count_read(shard, read.target());
    }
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
