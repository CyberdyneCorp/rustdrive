//! The audit chain cannot fork with two writers (phase 7, task 1.2; streams.md S4).
//!
//! Two `AuditWriter`s with independent locks, so both believe they lead (a split brain), drain
//! 1,000 audited events into one database. The primary key `(tenant_id, seq)` and the
//! `audit_check_link` trigger refuse the losing append of each race with `conflict`, the
//! refused events stay in `audit_pending`, and the chains verify.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role that may create databases); skipped otherwise
//! (with a `skipping` line), or failed when `RUSTDRIVE_REQUIRE_DATABASE` is set. The test runs in
//! its own database and drops it, pass or fail; it fails rather than hangs when the writers do
//! not drain the events within `DRAIN_LIMIT`.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use rustdrive_application::audit::{
    AuditWriter, CheckpointPolicy, VerifyPolicy, WriterSettings, verify_chain,
};
use rustdrive_application::fakes::{FakeKms, FakeSingletonLock};
use rustdrive_application::ports::Clock;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::{AppError, ErrorCode, UnitOfWork};
use rustdrive_domain::{EventKind, NewEvent, SubjectId, TenantId};
use rustdrive_postgres::{Database, DbSettings, PgAuditLog, PgUnitOfWork};
use sqlx::{Connection, PgConnection};
use tokio::task::JoinSet;
use uuid::Uuid;

const EVENTS: usize = 1_000;
const PRODUCERS: usize = 4;

/// How long the writers may take to drain every event before the test fails instead of hanging.
const DRAIN_LIMIT: Duration = Duration::from_secs(120);

/// A scratch database, dropped (with its connections) when the test ends, pass or fail.
struct Scratch {
    admin_url: String,
    name: String,
    db: Database,
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let (url, name) = (self.admin_url.clone(), self.name.clone());
        // A fresh runtime on its own thread: `drop` cannot await on the test's runtime.
        let cleanup = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let mut admin = PgConnection::connect(&url).await.unwrap();
                let sql = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
                sqlx::query(sqlx::AssertSqlSafe(sql))
                    .execute(&mut admin)
                    .await
                    .unwrap();
            });
        });
        let _ = cleanup.join();
    }
}

/// The admin URL of the test server; `None` (with a `skipping` line) when it is unset. Panics
/// instead when `RUSTDRIVE_REQUIRE_DATABASE` is set, so CI cannot pass this test by skipping.
fn database_url() -> Option<String> {
    let url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok();
    if url.is_none() {
        assert!(
            std::env::var_os("RUSTDRIVE_REQUIRE_DATABASE").is_none(),
            "RUSTDRIVE_REQUIRE_DATABASE is set but RUSTDRIVE_TEST_DATABASE_URL is not"
        );
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL is not set");
    }
    url
}

impl Scratch {
    async fn create() -> Option<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let admin_url = database_url()?;
        let name = format!(
            "rd_test_audit_two_writers_{}_{}_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        );
        let mut admin = PgConnection::connect(&admin_url).await.unwrap();
        // `name` is a prefix plus digits and underscores, so interpolating it is safe.
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&mut admin)
            .await
            .unwrap();
        let (base, _) = admin_url.rsplit_once('/').unwrap();
        let db = Database::connect_lazy(&DbSettings {
            url: format!("{base}/{name}"),
            max_connections: 16,
        })
        .unwrap();
        // The guard exists from here on, so a failed migration still drops the database.
        let scratch = Self {
            admin_url,
            name,
            db,
        };
        scratch.db.migrate().await.unwrap();
        Some(scratch)
    }
}

async fn seed_tenant(db: &Database, n: u128) -> TenantId {
    let id = Uuid::from_u128(n);
    sqlx::query(
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                              locator_secret_wrapped, object_secret_wrapped)
         VALUES ($1, 'org-' || $2, 'Org', $2, 'k', '\\x00', '\\x00', '\\x00')",
    )
    .bind(id)
    .bind(format!("{n:x}"))
    .execute(db.pool())
    .await
    .unwrap();
    TenantId::from_uuid(id)
}

/// Small batches, so the writers race often. No checkpoint falls due: the shared `FakeKms` does
/// not sign with Ed25519, so `verify_chain` would refuse its signatures.
fn settings() -> WriterSettings {
    WriterSettings {
        batch: 25,
        checkpoints: CheckpointPolicy {
            every_entries: 10_000,
            every: Duration::from_hours(1),
        },
        signing_key: KmsKeyId("audit-key".into()),
    }
}

/// A writer with its own lock: it always believes it leads.
fn writer(db: &Database) -> AuditWriter {
    AuditWriter::new(
        Arc::new(PgAuditLog::new(db)),
        Arc::new(FakeSingletonLock::default()),
        Arc::new(FakeKms),
        Arc::new(SystemClock),
        settings(),
    )
}

/// Commits `count` audited events, alternating between the tenants, one per transaction.
async fn produce(db: Database, tenants: [TenantId; 2], from: usize, count: usize) {
    let uow = PgUnitOfWork::new(&db);
    for n in from..from + count {
        let event = NewEvent::new(
            tenants[n % 2],
            EventKind::AuthzDenied,
            Some(SubjectId::new("eve")),
        )
        .field("target_kind", "node")
        .field("target", format!("n-{n}"));
        let mut tx = uow.begin().await.unwrap();
        tx.events().append(&event).await.unwrap();
        tx.commit().await.unwrap();
    }
}

/// Ticks `writer` until `done` is set and a later tick finds nothing to append; returns
/// every error a tick reported.
async fn race(writer: AuditWriter, done: Arc<AtomicBool>) -> Vec<AppError> {
    let mut errors = Vec::new();
    loop {
        let finishing = done.load(Ordering::SeqCst);
        match writer.tick().await {
            Ok(report) if finishing && report.appended == 0 => return errors,
            Ok(_) => {}
            Err(err) => errors.push(err),
        }
        tokio::task::yield_now().await;
    }
}

async fn count(db: &Database, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .fetch_one(db.pool())
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_writers_that_both_lead_conflict_but_never_fork_or_lose_an_event() {
    let Some(scratch) = Scratch::create().await else {
        return;
    };
    let db = scratch.db.clone();
    let tenants = [seed_tenant(&db, 0xA).await, seed_tenant(&db, 0xB).await];

    let mut producers = JoinSet::new();
    let share = EVENTS / PRODUCERS;
    for p in 0..PRODUCERS {
        producers.spawn(produce(db.clone(), tenants, p * share, share));
    }
    let done = Arc::new(AtomicBool::new(false));
    let writers = [
        tokio::spawn(race(writer(&db), done.clone())),
        tokio::spawn(race(writer(&db), done.clone())),
    ];
    let drained = tokio::time::timeout(DRAIN_LIMIT, async {
        while let Some(produced) = producers.join_next().await {
            produced.unwrap();
        }
        done.store(true, Ordering::SeqCst);
        let mut errors = Vec::new();
        for w in writers {
            errors.extend(w.await.unwrap());
        }
        errors
    })
    .await;
    let errors = drained.unwrap_or_else(|_| {
        panic!("the writers did not drain {EVENTS} events within {DRAIN_LIMIT:?}")
    });

    let unexpected: Vec<_> = errors
        .iter()
        .filter(|e| e.code() != ErrorCode::Conflict)
        .collect();
    assert!(unexpected.is_empty(), "only conflicts: {unexpected:?}");
    eprintln!("two writers: {} conflicting appends refused", errors.len());
    assert!(
        !errors.is_empty(),
        "the writers never raced; nothing was proven"
    );

    // Nothing lost: every audited event is chained exactly once, none is left pending.
    let pending = count(&db, "SELECT count(*) FROM audit_pending").await;
    let chained = count(&db, "SELECT count(DISTINCT event_seq) FROM audit_log").await;
    let entries = count(&db, "SELECT count(*) FROM audit_log").await;
    assert_eq!((chained, entries, pending), (1_000, 1_000, 0));

    let log = PgAuditLog::new(&db);
    let s = settings();
    let policy = VerifyPolicy::for_writer(s.checkpoints, s.batch, [s.signing_key.0]);
    for tenant in tenants {
        let report = verify_chain(&log, &FakeKms, &policy, tenant, 1, SystemClock.now())
            .await
            .unwrap();
        assert!(report.ok(), "{report:?}");
    }
    drop(scratch);
}
