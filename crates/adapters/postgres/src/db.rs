//! Connection pool, embedded migrations, the shard identity check and the readiness probe.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::{AppError, HealthProbe, ProbeError};
use rustdrive_domain::shard::ShardId;
use sqlx::migrate::Migrator;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, PgConnection, PgPool};
use uuid::Uuid;

use crate::error::redact;
use crate::replica::ReplicaPool;

/// Migrations from `migrations/`, embedded in the binary. Forward-only (decision A2): a merged
/// migration is never edited, and a second run applies nothing.
pub static MIGRATOR: Migrator = sqlx::migrate!("../../../migrations");

/// How long a pool waits for a connection, and the probe for its identity check.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(3);

/// SQLSTATE `undefined_function`: a database without migration 1107 has no identity.
const UNDEFINED_FUNCTION: &str = "42883";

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

/// Which shard of which installation a database must be (`schema_meta`, migration 1107; phase
/// 8, decision T13). Without an installation only the shard ID is compared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardIdentity {
    pub shard: ShardId,
    pub installation: Option<Uuid>,
    /// A database that claimed no identity at all is accepted too (a single database upgraded
    /// from phase 7 before `rustdrive admin catalog init`). One that claims another shard ID is
    /// refused all the same.
    pub tolerate_unclaimed: bool,
}

impl ShardIdentity {
    /// The identity a database must claim: shard `shard`, of `installation` when one is given.
    pub fn claimed(shard: ShardId, installation: Option<Uuid>) -> Self {
        Self {
            shard,
            installation,
            tolerate_unclaimed: false,
        }
    }

    /// Shard `shard`, or no identity at all: never another shard's database.
    pub fn claimed_or_unclaimed(shard: ShardId) -> Self {
        Self {
            shard,
            installation: None,
            tolerate_unclaimed: true,
        }
    }
}

impl fmt::Display for ShardIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "shard {}", self.shard)?;
        if let Some(installation) = self.installation {
            write!(f, " of installation {installation}")?;
        }
        if self.tolerate_unclaimed {
            f.write_str(" (or no identity)")?;
        }
        Ok(())
    }
}

/// What the database says it is; `None` where it has claimed nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FoundIdentity {
    shard: Option<String>,
    installation: Option<Uuid>,
}

impl FoundIdentity {
    fn is_unclaimed(&self) -> bool {
        self.shard.is_none() && self.installation.is_none()
    }

    fn matches(&self, expected: &ShardIdentity) -> bool {
        if expected.tolerate_unclaimed && self.is_unclaimed() {
            return true;
        }
        self.shard.as_deref() == Some(expected.shard.as_str())
            && expected
                .installation
                .is_none_or(|id| self.installation == Some(id))
    }
}

impl fmt::Display for FoundIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.shard, self.installation) {
            (None, None) => f.write_str("no identity (run `rustdrive admin shard add`)"),
            (shard, installation) => {
                write!(f, "shard {}", shard.as_deref().unwrap_or("(none)"))?;
                match installation {
                    Some(id) => write!(f, " of installation {id}"),
                    None => Ok(()),
                }
            }
        }
    }
}

/// The identity check of a shard's pool: every new connection reads the database's identity
/// and is refused unless it is the configured one, so a URL pointing at another shard's
/// database serves nothing. A mismatch is remembered: transactions fail fast with
/// `shard_unavailable` until a probe finds the right identity again.
#[derive(Debug)]
pub(crate) struct IdentityCheck {
    expected: ShardIdentity,
    /// `None` until a connection was checked; the mismatch's description once one failed.
    state: Mutex<Option<Result<(), String>>>,
}

impl IdentityCheck {
    fn new(expected: ShardIdentity) -> Self {
        Self {
            expected,
            state: Mutex::default(),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Option<Result<(), String>>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The mismatch found by the last check, if it failed.
    fn refused(&self) -> Option<String> {
        self.state().clone().and_then(Result::err)
    }

    /// Checks `conn` and remembers the outcome. A query error is passed on and changes nothing.
    /// The readiness probe of a shard (`shard_probe`) checks its own connection with it, so a
    /// probe that finds the right identity again clears a recorded mismatch.
    pub(crate) async fn verify(
        &self,
        conn: &mut PgConnection,
    ) -> Result<Result<(), String>, sqlx::Error> {
        let found = read_identity(conn).await?;
        let outcome = if found.matches(&self.expected) {
            Ok(())
        } else {
            let mismatch = format!(
                "shard identity mismatch: expected {}, found {found}",
                self.expected
            );
            tracing::error!(expected = %self.expected, found = %found, "{mismatch}");
            Err(mismatch)
        };
        *self.state() = Some(outcome.clone());
        Ok(outcome)
    }

    /// The pool's `after_connect`: a connection to the wrong database is closed.
    async fn on_connect(&self, conn: &mut PgConnection) -> Result<(), sqlx::Error> {
        self.verify(conn)
            .await?
            .map_err(|mismatch| sqlx::Error::Configuration(mismatch.into()))
    }

    /// The probe's check: once a check passed, the pool's own checks are enough; otherwise a
    /// connection of its own outside the pool (which would retry a refused connection until
    /// its acquire timeout) settles it.
    async fn probe(&self, options: &PgConnectOptions) -> Result<(), String> {
        if matches!(*self.state(), Some(Ok(()))) {
            return Ok(());
        }
        let connect = tokio::time::timeout(ACQUIRE_TIMEOUT, PgConnection::connect_with(options));
        let mut conn = match connect.await {
            Ok(conn) => conn.map_err(|e| redact(&e))?,
            Err(_) => return Err("cannot reach the database: timed out".into()),
        };
        let outcome = self.verify(&mut conn).await.map_err(|e| redact(&e));
        let _ = conn.close().await;
        outcome?
    }
}

/// `rustdrive_shard_identity()`; nothing on a database migrated before phase 8.
async fn read_identity(conn: &mut PgConnection) -> Result<FoundIdentity, sqlx::Error> {
    let row: Result<(Option<String>, Option<Uuid>), sqlx::Error> =
        sqlx::query_as("SELECT shard_id, installation_id FROM rustdrive_shard_identity()")
            .fetch_one(&mut *conn)
            .await;
    match row {
        Ok((shard, installation)) => Ok(FoundIdentity {
            shard,
            installation,
        }),
        Err(sqlx::Error::Database(db)) if db.code().as_deref() == Some(UNDEFINED_FUNCTION) => {
            Ok(FoundIdentity {
                shard: None,
                installation: None,
            })
        }
        Err(err) => Err(err),
    }
}

/// The connection pool of one shard, shared by every role in the process, and the optional
/// replica pool of read transactions (phase 7, decision S7).
/// Called once for every new connection, after the pool's own connect checks.
pub(crate) type ConnectHook = std::sync::Arc<dyn Fn() + Send + Sync>;

#[derive(Debug, Clone)]
pub struct Database {
    pool: PgPool,
    replica: Option<ReplicaPool>,
    /// The `shard` label of the pool gauges.
    shard: ShardId,
    identity: Option<Arc<IdentityCheck>>,
}

impl Database {
    /// Builds a lazy pool: no connection is made until first use, so the process can start and
    /// report `database` as failing on `/readyz` instead of crashing. The database's identity
    /// is not checked; its pool gauges are labelled shard `s0`.
    pub fn connect_lazy(settings: &DbSettings) -> Result<Self, DbError> {
        let pool = pool_options(settings, None, None)
            .connect_lazy(&settings.url)
            .map_err(|e| DbError::Connect(redact(&e)))?;
        Ok(Self {
            pool,
            replica: None,
            shard: ShardId::single(),
            identity: None,
        })
    }

    /// A lazy pool to shard `expected.shard`'s database (phase 8, T13): each connection checks
    /// that the database claims `expected` (`rustdrive admin shard add`), and one that does not
    /// (another shard's database, or one that claimed nothing) is closed. Transactions then
    /// fail with `shard_unavailable` and [`HealthProbe::check`] names both identities.
    ///
    /// Only [`HealthProbe::check`] clears a recorded mismatch once the operator fixed the URL
    /// or the identity, so the runtime must register every shard's `Database` as a readiness
    /// probe (W2-RUNTIME); a shard that is never probed stays refused. A replica attached with
    /// [`Database::with_replica`] is not checked: it replays this database, and a tenant read
    /// there still passes the gate against residency rows replayed from this primary.
    pub fn connect_shard_lazy(
        settings: &DbSettings,
        expected: ShardIdentity,
    ) -> Result<Self, DbError> {
        let options: PgConnectOptions = settings
            .url
            .parse()
            .map_err(|e| DbError::Connect(redact(&e)))?;
        let check = Arc::new(IdentityCheck::new(expected.clone()));
        let on_connect = check.clone();
        let pool = pool_options(settings, Some(on_connect), None).connect_lazy_with(options);
        Ok(Self {
            pool,
            replica: None,
            shard: expected.shard,
            identity: Some(check),
        })
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// The same pool, its gauges labelled `shard`: a shard served without the identity check
    /// ([`Database::connect_lazy`]) is still reported under its own ID (T22).
    #[must_use]
    pub fn labelled(mut self, shard: ShardId) -> Self {
        self.shard = shard;
        self
    }

    /// The shard this database is: the configured one, `s0` without an identity check.
    pub fn shard(&self) -> &ShardId {
        &self.shard
    }

    /// A database over a pool built elsewhere: the acquisition probe's counted pool
    /// (`testing::acquire_probe`).
    #[cfg(feature = "testing")]
    pub(crate) fn from_pool(pool: PgPool) -> Self {
        Self {
            pool,
            replica: None,
            shard: ShardId::single(),
            identity: None,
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

    /// The identity check, for the unit of work's fail-fast ([`refusal`]).
    pub(crate) fn identity_check(&self) -> Option<Arc<IdentityCheck>> {
        self.identity.clone()
    }

    /// The identity this pool checks, when it checks one ([`Database::connect_shard_lazy`]).
    pub fn expected_identity(&self) -> Option<&ShardIdentity> {
        self.identity.as_deref().map(|check| &check.expected)
    }

    /// The mismatch the pool's identity check last found, naming the expected and the found
    /// identity; `None` while the database is the configured shard or nothing was checked.
    pub fn identity_mismatch(&self) -> Option<String> {
        self.identity.as_deref().and_then(IdentityCheck::refused)
    }

    /// Sets `rustdrive_db_pool_connections{pool,state,shard}` for this pool, named `pool`
    /// (`primary` or `lock`; phase 7, S12; the `shard` label is phase 8's, T22). The metrics
    /// scrape calls it.
    pub fn record_pool_metrics(&self, pool: &'static str) {
        let (size, idle) = (self.pool.size(), self.pool.num_idle());
        rustdrive_application::metrics::record_pool(self.shard.as_str(), pool, size, idle);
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

/// The pool every shard database uses: size, acquire timeout and connect checks. It is the
/// only place that sets `after_connect` (sqlx keeps one per pool): the identity check
/// (`identity`) runs first and refuses a connection to the wrong database, then `on_connect`
/// (the test-only counted pool's hook), so the counted pool keeps the checks.
pub(crate) fn pool_options(
    settings: &DbSettings,
    identity: Option<Arc<IdentityCheck>>,
    on_connect: Option<ConnectHook>,
) -> PgPoolOptions {
    let options = PgPoolOptions::new()
        .max_connections(settings.max_connections)
        .acquire_timeout(ACQUIRE_TIMEOUT);
    if identity.is_none() && on_connect.is_none() {
        return options;
    }
    options.after_connect(move |conn, _| {
        let (identity, on_connect) = (identity.clone(), on_connect.clone());
        Box::pin(async move {
            if let Some(check) = identity {
                check.on_connect(conn).await?;
            }
            if let Some(hook) = on_connect {
                hook();
            }
            Ok(())
        })
    })
}

/// The 503 a transaction fails with while the database is known to be another shard's:
/// `shard_unavailable`, naming the mismatch in its source (never shown to clients).
pub(crate) fn refusal(check: &IdentityCheck) -> Option<AppError> {
    check
        .refused()
        .map(|mismatch| AppError::shard_unavailable().with_source(mismatch))
}

#[async_trait]
impl HealthProbe for Database {
    fn name(&self) -> &'static str {
        "database"
    }

    /// Ready when the database answers, is the configured shard (when an identity is
    /// configured) and its schema matches this binary's migrations.
    async fn check(&self) -> Result<(), ProbeError> {
        if let Some(check) = &self.identity {
            check
                .probe(&self.pool.connect_options())
                .await
                .map_err(ProbeError)?;
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn expected(installation: Option<Uuid>) -> ShardIdentity {
        ShardIdentity::claimed(ShardId::parse("s1").unwrap(), installation)
    }

    /// A node that tolerates an unclaimed database (a phase-7 single database before `catalog
    /// init`) still refuses one that claims another shard.
    #[test]
    fn a_tolerant_identity_accepts_no_identity_but_never_another_shard() {
        let tolerant = ShardIdentity::claimed_or_unclaimed(ShardId::parse("s1").unwrap());
        let unclaimed = FoundIdentity {
            shard: None,
            installation: None,
        };
        assert!(unclaimed.matches(&tolerant));
        let same = FoundIdentity {
            shard: Some("s1".into()),
            installation: Some(Uuid::from_u128(7)),
        };
        assert!(same.matches(&tolerant));
        let other = FoundIdentity {
            shard: Some("s0".into()),
            installation: Some(Uuid::from_u128(7)),
        };
        assert!(!other.matches(&tolerant));
        assert_eq!(tolerant.to_string(), "shard s1 (or no identity)");
    }

    #[test]
    fn an_identity_matches_its_shard_and_installation_when_one_is_expected() {
        let installation = Uuid::from_u128(7);
        let found = FoundIdentity {
            shard: Some("s1".into()),
            installation: Some(installation),
        };
        assert!(found.matches(&expected(None)));
        assert!(found.matches(&expected(Some(installation))));
        assert!(!found.matches(&expected(Some(Uuid::from_u128(8)))));
        let other = FoundIdentity {
            shard: Some("s0".into()),
            installation: Some(installation),
        };
        assert!(!other.matches(&expected(None)));
        let unclaimed = FoundIdentity {
            shard: None,
            installation: None,
        };
        assert!(!unclaimed.matches(&expected(None)));
    }

    #[test]
    fn a_mismatch_names_both_identities() {
        let found = FoundIdentity {
            shard: Some("s0".into()),
            installation: None,
        };
        let text = format!("expected {}, found {found}", expected(None));
        assert_eq!(text, "expected shard s1, found shard s0");
        let unclaimed = FoundIdentity {
            shard: None,
            installation: None,
        };
        assert!(unclaimed.to_string().starts_with("no identity"));
    }
}
