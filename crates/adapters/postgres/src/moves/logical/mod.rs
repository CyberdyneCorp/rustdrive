//! The replication plane of an online tenant move (phase 9, decisions L1–L13):
//! [`PgTenantReplicator`], the [`TenantReplicator`] over each shard's `move_admin_url`.
//!
//! - [`publication`]: the tenant's row-filtered publication on the source, generated from the
//!   manifest and read back before anything subscribes (L2, L3, L5).
//! - `subscription`: the destination's native subscription (L1, L2), the shards'
//!   `move_replication` records (L9) and the applied-key log (L8).
//! - `progress`: table sync states, lag, retained WAL and errors (L7, L10), the final-position
//!   marker and the replication origin's progress (L8).
//! - `restart`: the subscription enabled again, after an unfence (L16) or to restart a table
//!   sync a worker error stopped, with the stale table-sync slots of unfinished tables dropped
//!   first (L10).
//! - `reported`: the metrics of the running moves (L18), from their last progress until their
//!   teardown.
//! - `teardown`: each side's replication objects removed, the other side up or down (L11), and
//!   the objects a shard holds (the janitor's list).
//! - `prereqs`: the prerequisites probe (L13).
//!
//! Every statement runs on a connection without statement logging: `CREATE SUBSCRIPTION`
//! carries the source's replication connection string, which must never reach a log (L12).
//! Identifiers are generated (`rd_move_<32 hex>`, manifest table names) and quoted; the tenant
//! and move IDs are UUIDs; the connection string is the only free text interpolated, as an
//! escaped literal, because DDL takes no parameters.

mod prereqs;
mod progress;
pub mod publication;
mod reported;
mod restart;
mod subscription;
mod teardown;

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::tenant_moves::MoveId;
use rustdrive_application::ports::tenant_replicator::{
    AppliedKey, Lsn, ProbeReport, ReplicatedMove, ReplicationObject, ReplicationProgress,
    ReplicationSide, ReplicationStarted, TenantReplicator,
};
use rustdrive_domain::shard::ShardId;
use sqlx::pool::PoolConnection;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, ConnectOptions, PgConnection, PgPool, Postgres};

pub use prereqs::{sslmodes, verifies_server};

use super::ident;
use crate::error::redact;

/// Connections per shard: the mover runs one step of one move at a time.
const POOL_CONNECTIONS: u32 = 2;

/// How long a call waits for a connection: a stopped shard answers 503 quickly.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5);

/// A connection string that never prints.
#[derive(Clone)]
struct Secret(String);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

/// One shard as the replicator reaches it.
#[derive(Debug, Clone)]
pub struct ReplicationShard {
    /// `move_admin_url`: the schema owner, which creates and drops publications and
    /// subscriptions, and on the source drops replication slots (`REPLICATION`).
    admin: PgPool,
    /// `replication_url`: how the other shards' subscriptions reach this one as a source.
    replication_url: Option<Secret>,
}

impl ReplicationShard {
    /// A lazy pool on `admin_url`, without statement logging, and the shard's
    /// `replication_url` (if configured). 400 `invalid` for a malformed URL, never quoting it.
    pub fn connect_lazy(
        admin_url: &str,
        replication_url: Option<String>,
    ) -> Result<Self, AppError> {
        let options = PgConnectOptions::from_str(admin_url)
            .map_err(|e| AppError::invalid(format!("move_admin_url: {}", redact(&e))))?
            .disable_statement_logging();
        let admin = PgPoolOptions::new()
            .max_connections(POOL_CONNECTIONS)
            .acquire_timeout(ACQUIRE_TIMEOUT)
            .connect_lazy_with(options);
        Ok(Self {
            admin,
            replication_url: replication_url.map(Secret),
        })
    }
}

/// How the replicator creates subscriptions.
#[derive(Debug, Clone, Copy, Default)]
pub struct ReplicatorSettings {
    /// `move.online.allow_insecure_transport`: a `replication_url` without
    /// `sslmode=verify-full` is accepted (kind and CI only, L12).
    pub allow_insecure_transport: bool,
    /// Subscriptions keep their slot across a source failover (`failover = true`, ≥ 17): set
    /// when the sources' standbys synchronize slots.
    pub failover: bool,
}

/// The [`TenantReplicator`] over every shard it is given.
pub struct PgTenantReplicator {
    shards: BTreeMap<ShardId, ReplicationShard>,
    settings: ReplicatorSettings,
    /// The running moves' last progress, behind the L18 metrics.
    reported: Mutex<reported::Reported>,
}

impl fmt::Debug for PgTenantReplicator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgTenantReplicator")
            .field("shards", &self.shards.keys().collect::<Vec<_>>())
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl PgTenantReplicator {
    pub fn new(shards: BTreeMap<ShardId, ReplicationShard>, settings: ReplicatorSettings) -> Self {
        Self {
            shards,
            settings,
            reported: Mutex::default(),
        }
    }

    fn reported(&self) -> std::sync::MutexGuard<'_, reported::Reported> {
        self.reported.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn shard(&self, id: &ShardId) -> Result<&ReplicationShard, AppError> {
        self.shards.get(id).ok_or_else(|| {
            AppError::invalid(format!("shard {id} is not served by this replicator"))
        })
    }

    /// A connection to `id` as its schema owner; 503 `shard_unavailable` when it is down.
    async fn conn(&self, id: &ShardId) -> Result<PoolConnection<Postgres>, AppError> {
        self.shard(id)?
            .admin
            .acquire()
            .await
            .map_err(|e| step_err("connect", e))
    }

    /// The source's replication connection string, refused (409 `conflict`) when it is not
    /// configured or does not verify the server and insecure transport is not allowed (L12).
    fn conninfo(&self, source: &ShardId) -> Result<String, AppError> {
        let url = self
            .shard(source)?
            .replication_url
            .as_ref()
            .ok_or_else(|| {
                AppError::conflict(format!(
                    "database.shards.{source}.replication_url is not set"
                ))
            })?;
        if !self.settings.allow_insecure_transport && !verifies_server(&url.0) {
            return Err(AppError::conflict(format!(
                "database.shards.{source}.replication_url must set sslmode=verify-full"
            )));
        }
        Ok(url.0.clone())
    }
}

#[async_trait]
impl TenantReplicator for PgTenantReplicator {
    async fn probe(&self, from: &ShardId, to: &ShardId) -> Result<ProbeReport, AppError> {
        prereqs::probe(self, from, to).await
    }

    async fn start(&self, m: &ReplicatedMove) -> Result<ReplicationStarted, AppError> {
        subscription::start(self, m).await
    }

    async fn progress(&self, m: &ReplicatedMove) -> Result<ReplicationProgress, AppError> {
        let report = progress::read(self, m).await?;
        self.reported().record(m, &report);
        Ok(report)
    }

    async fn start_tracking(&self, m: &ReplicatedMove) -> Result<(), AppError> {
        subscription::start_tracking(&mut *self.conn(&m.to).await?, m.id).await
    }

    async fn emit_marker(&self, m: &ReplicatedMove, seq: u32) -> Result<Lsn, AppError> {
        progress::emit_marker(&mut *self.conn(&m.from).await?, m, seq).await
    }

    async fn applied_through(&self, m: &ReplicatedMove, lsn: Lsn) -> Result<bool, AppError> {
        let applied = progress::origin_progress(&mut *self.conn(&m.to).await?, &m.name()).await?;
        Ok(applied.is_some_and(|applied| applied >= lsn))
    }

    async fn applied_keys(&self, m: &ReplicatedMove) -> Result<Vec<AppliedKey>, AppError> {
        subscription::applied_keys(&mut *self.conn(&m.to).await?, m.id).await
    }

    async fn disable(&self, m: &ReplicatedMove) -> Result<(), AppError> {
        subscription::set_enabled(&mut *self.conn(&m.to).await?, &m.name(), false).await
    }

    async fn enable(&self, m: &ReplicatedMove) -> Result<(), AppError> {
        restart::enable(self, m).await
    }

    async fn teardown(
        &self,
        shard: &ShardId,
        side: ReplicationSide,
        id: MoveId,
    ) -> Result<(), AppError> {
        // A move torn down no longer runs, whether this side's teardown succeeds or is retried.
        self.reported().forget(id);
        let mut conn = self.conn(shard).await?;
        match side {
            ReplicationSide::Destination => teardown::destination(&mut conn, id).await,
            ReplicationSide::Source => teardown::source(&mut conn, id).await,
        }
    }

    async fn list_objects(&self, shard: &ShardId) -> Result<Vec<ReplicationObject>, AppError> {
        teardown::list_objects(&mut *self.conn(shard).await?).await
    }
}

/// A failed statement of `step`: connection trouble is 503 `shard_unavailable` (retried by
/// the move), anything else `internal`, naming the step and the SQLSTATE but never the
/// statement or the server's message (which may quote a connection string).
#[allow(
    clippy::needless_pass_by_value,
    reason = "shaped for `map_err(|e| step_err(step, e))`"
)]
fn step_err(step: &str, err: sqlx::Error) -> AppError {
    let message = format!("{step}: {}", redact(&err));
    if unreachable(&err) {
        AppError::shard_unavailable().with_source(message)
    } else {
        AppError::internal(message)
    }
}

/// The shard cannot serve the statement right now: no connection, or a server answering
/// with a connection exception (class 08) or while it shuts down or recovers
/// (`admin_shutdown` 57P01, `crash_shutdown` 57P02, `cannot_connect_now` 57P03).
fn unreachable(err: &sqlx::Error) -> bool {
    match err {
        sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed | sqlx::Error::Io(_) => true,
        sqlx::Error::Database(db) => db.code().is_some_and(|code| {
            code.starts_with("08") || matches!(code.as_ref(), "57P01" | "57P02" | "57P03")
        }),
        _ => false,
    }
}

/// Runs `sql` (DDL built from generated names) as a simple query.
async fn exec(conn: &mut PgConnection, step: &str, sql: &str) -> Result<(), AppError> {
    sqlx::raw_sql(AssertSqlSafe(sql.to_owned()))
        .execute(conn)
        .await
        .map(|_| ())
        .map_err(|e| step_err(step, e))
}

/// `text` as an escape string literal, read the same whatever
/// `standard_conforming_strings` is.
fn literal(text: &str) -> String {
    format!("E'{}'", text.replace('\\', "\\\\").replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use rustdrive_application::ErrorCode;

    use super::*;

    /// A server error with SQLSTATE `code`.
    #[derive(Debug)]
    struct ServerError(&'static str);

    impl fmt::Display for ServerError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "server error {}", self.0)
        }
    }

    impl std::error::Error for ServerError {}

    impl sqlx::error::DatabaseError for ServerError {
        fn message(&self) -> &str {
            self.0
        }

        fn code(&self) -> Option<std::borrow::Cow<'_, str>> {
            Some(self.0.into())
        }

        fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
            self
        }

        fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
            self
        }

        fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
            self
        }

        fn kind(&self) -> sqlx::error::ErrorKind {
            sqlx::error::ErrorKind::Other
        }
    }

    pub(super) fn db_error(code: &'static str) -> sqlx::Error {
        sqlx::Error::database(ServerError(code))
    }

    #[test]
    fn a_shard_that_cannot_serve_is_unavailable_and_other_errors_internal() {
        for unavailable in [
            sqlx::Error::PoolTimedOut,
            sqlx::Error::PoolClosed,
            sqlx::Error::Io(std::io::ErrorKind::ConnectionRefused.into()),
            db_error("08006"),
            db_error("08001"),
            db_error("57P01"),
            db_error("57P02"),
            db_error("57P03"),
        ] {
            let err = step_err("read the slots", unavailable);
            assert_eq!(err.code(), ErrorCode::ShardUnavailable, "{err:?}");
        }
        for internal in [
            db_error("42501"),
            db_error("57014"),
            db_error("55006"),
            sqlx::Error::RowNotFound,
        ] {
            let err = step_err("drop the slots", internal);
            assert_eq!(err.code(), ErrorCode::Internal, "{err:?}");
        }
        let err = step_err("drop the slots", db_error("42501"));
        let debug = format!("{err:?}");
        assert!(
            debug.contains("drop the slots: database error 42501"),
            "{debug}"
        );
    }

    #[test]
    fn literals_escape_quotes_and_backslashes() {
        assert_eq!(literal("a'b\\c"), "E'a''b\\\\c'");
        assert_eq!(literal(""), "E''");
    }

    #[tokio::test]
    async fn connection_strings_never_print() {
        let shard = Secret("postgres://u:hunter2@h/db".into());
        assert_eq!(format!("{shard:?}"), "[redacted]");
        let err =
            ReplicationShard::connect_lazy("postgres://u:hunter2@h:port/db", None).unwrap_err();
        assert!(!err.detail().contains("hunter2"), "{}", err.detail());
    }

    #[tokio::test]
    async fn the_source_connection_must_verify_the_server() {
        let s0 = ShardId::parse("s0").unwrap();
        let url = |mode: &str| format!("postgres://r:pw@h/db?sslmode={mode}");
        let replicator = |url: Option<String>, allow_insecure_transport| {
            let shard = ReplicationShard::connect_lazy("postgres://a:pw@127.0.0.1:1/db", url);
            let settings = ReplicatorSettings {
                allow_insecure_transport,
                failover: false,
            };
            PgTenantReplicator::new(BTreeMap::from([(s0.clone(), shard.unwrap())]), settings)
        };
        let secure = replicator(Some(url("verify-full")), false);
        assert_eq!(secure.conninfo(&s0).unwrap(), url("verify-full"));
        let insecure = replicator(Some(url("disable")), false);
        let err = insecure.conninfo(&s0).unwrap_err();
        assert_eq!(err.code(), ErrorCode::Conflict);
        assert!(!err.detail().contains("pw"), "{}", err.detail());
        let allowed = replicator(Some(url("disable")), true);
        assert!(allowed.conninfo(&s0).is_ok());
        let missing = replicator(None, true);
        assert!(
            missing
                .conninfo(&s0)
                .unwrap_err()
                .detail()
                .contains("replication_url")
        );
        let other = ShardId::parse("s9").unwrap();
        assert_eq!(
            secure.conninfo(&other).unwrap_err().code(),
            ErrorCode::InvalidRequest
        );
    }
}
