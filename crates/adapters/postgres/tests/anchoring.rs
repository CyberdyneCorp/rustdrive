//! Checkpoint anchoring on Postgres (phase 6, W2-ANCHOR): the setting and anchor repositories,
//! and the scan, job and verify step over the real audit tables with the fake Arweave gateway.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a superuser: the tamper test disables the append-only
//! triggers, as phase 1's tamper test does); skipped otherwise. Each test runs in its own
//! database, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::audit::anchors::AnchorStatus;
use rustdrive_application::audit::{AuditWriter, CheckpointPolicy, WriterSettings};
use rustdrive_application::fakes::{FakeArweave, FakeClock, FakeKms, FakeSingletonLock};
use rustdrive_application::jobs::{
    Backoff, Finished, JobRegistry, JobRunner, SingletonTask, WorkerSettings,
};
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::ports::{Clock, SingletonLock};
use rustdrive_application::usecases::anchoring::verify::anchor_step;
use rustdrive_application::usecases::anchoring::{
    AnchorJob, AnchorPorts, AnchorScan, AnchorSettings, SCAN_NAME,
};
use rustdrive_application::{ErrorCode, UnitOfWork};
use rustdrive_domain::{
    AnchorState, AnchoringSettings, ArweaveId, AuditAnchor, EventKind, NewEvent, SubjectId,
    TenantId, Winston,
};
use rustdrive_postgres::{Database, DbSettings, PgAuditLog, PgUnitOfWork};
use sqlx::Connection;
use uuid::Uuid;

/// A fresh database, dropped again when the test ends (pass or fail).
struct TestDb {
    db: Database,
    admin_url: String,
    name: String,
}

impl std::ops::Deref for TestDb {
    type Target = Database;
    fn deref(&self) -> &Database {
        &self.db
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let (url, name) = (self.admin_url.clone(), self.name.clone());
        // Drop runs inside the test's runtime, so the cleanup gets a runtime of its own.
        let cleanup = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let mut admin = sqlx::PgConnection::connect(&url).await.unwrap();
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

async fn fresh_db() -> Option<TestDb> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
    let name = format!(
        "rd_test_anchoring_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    );
    let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
    // `name` is a prefix plus digits and underscores, so interpolating it is safe.
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut admin)
        .await
        .unwrap();
    let (base, _) = admin_url.rsplit_once('/').unwrap();
    let db = Database::connect_lazy(&DbSettings {
        url: format!("{base}/{name}"),
        max_connections: 10,
    })
    .unwrap();
    let db = TestDb {
        db,
        admin_url,
        name,
    };
    db.migrate().await.unwrap();
    Some(db)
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

/// Commits `count` audited events and chains them in batches of 5, each batch signed.
async fn chain(db: &Database, tenant: TenantId, count: usize) {
    let uow = PgUnitOfWork::new(db);
    for n in 0..count {
        let event = NewEvent::new(tenant, EventKind::AuthzDenied, Some(SubjectId::new("eve")))
            .field("target_kind", "node")
            .field("target", format!("n-{n}"));
        let mut tx = uow.begin().await.unwrap();
        tx.events().append(&event).await.unwrap();
        tx.commit().await.unwrap();
    }
    let writer = AuditWriter::new(
        Arc::new(PgAuditLog::new(db)),
        Arc::new(FakeSingletonLock::default()),
        Arc::new(FakeKms),
        Arc::new(SystemClock),
        WriterSettings {
            batch: 5,
            checkpoints: CheckpointPolicy {
                every_entries: 5,
                every: Duration::from_hours(1),
            },
            signing_key: KmsKeyId("audit-key".into()),
        },
    );
    writer.tick().await.unwrap();
}

async fn execute_all(db: &Database, statements: &[&str]) {
    let mut conn = db.pool().acquire().await.unwrap();
    for sql in statements {
        sqlx::query(sqlx::AssertSqlSafe(*sql))
            .execute(&mut *conn)
            .await
            .unwrap();
    }
}

fn anchor(tenant: TenantId, seq: i64, state: AnchorState) -> AuditAnchor {
    AuditAnchor {
        tenant,
        checkpoint_seq: seq,
        state,
        item_id: None,
        bundle_tx: None,
        cost: Winston::ZERO,
        submitted_at: None,
        confirmed_at: None,
    }
}

#[tokio::test]
async fn the_setting_round_trips_and_lists_enabled_tenants_only() {
    let Some(db) = fresh_db().await else { return };
    let (a, b) = (seed_tenant(&db, 0xA).await, seed_tenant(&db, 0xB).await);
    let uow = PgUnitOfWork::new(&db);
    let mut tx = uow.begin().await.unwrap();
    assert_eq!(
        tx.anchoring_settings().get(a).await.unwrap(),
        AnchoringSettings::disabled(a)
    );
    let on = AnchoringSettings {
        enabled: true,
        interval_minutes: 30,
        updated_by: Some(SubjectId::new("root")),
        updated_at: Some(SystemClock.now()),
        ..AnchoringSettings::disabled(a)
    };
    tx.anchoring_settings().put(&on).await.unwrap();
    tx.anchoring_settings()
        .put(&AnchoringSettings::disabled(b))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let mut tx = uow.begin().await.unwrap();
    assert_eq!(tx.anchoring_settings().get(a).await.unwrap(), on);
    let enabled = tx.anchoring_settings().enabled().await.unwrap();
    assert_eq!(enabled, std::slice::from_ref(&on));
    // The schema refuses an interval below 15 minutes, as the use case does.
    let short = AnchoringSettings {
        interval_minutes: 14,
        ..on
    };
    let err = tx.anchoring_settings().put(&short).await.unwrap_err();
    assert_ne!(err.code(), ErrorCode::NotImplemented);
}

#[tokio::test]
async fn anchors_insert_once_update_and_page_newest_first() {
    let Some(db) = fresh_db().await else { return };
    let tenant = seed_tenant(&db, 0xA).await;
    let other = seed_tenant(&db, 0xB).await;
    chain(&db, tenant, 12).await;
    let uow = PgUnitOfWork::new(&db);
    let mut tx = uow.begin().await.unwrap();
    assert_eq!(
        tx.audit_anchors().newest_checkpoint(tenant).await.unwrap(),
        Some(10)
    );
    assert_eq!(
        tx.audit_anchors().newest_checkpoint(other).await.unwrap(),
        None
    );
    for seq in [5, 10, 15] {
        let fresh = anchor(tenant, seq, AnchorState::Pending);
        assert!(tx.audit_anchors().insert(&fresh).await.unwrap());
    }
    let again = anchor(tenant, 10, AnchorState::Failed);
    assert!(!tx.audit_anchors().insert(&again).await.unwrap());
    assert!(
        tx.audit_anchors()
            .insert(&anchor(other, 10, AnchorState::Pending))
            .await
            .unwrap()
    );

    let item = ArweaveId::parse("bNbA3TEQVL60xlgCcqdz4ZPHFZ711cZ3hmkpGttDt_U").unwrap();
    let confirmed = AuditAnchor {
        state: AnchorState::Confirmed,
        item_id: Some(item.clone()),
        bundle_tx: Some(item),
        cost: Winston::new(1234),
        submitted_at: Some(SystemClock.now()),
        confirmed_at: Some(SystemClock.now()),
        ..anchor(tenant, 10, AnchorState::Pending)
    };
    assert!(tx.audit_anchors().update(&confirmed).await.unwrap());
    let stored = tx.audit_anchors().get_for_update(tenant, 10).await.unwrap();
    assert_eq!(stored.as_ref(), Some(&confirmed));
    assert!(
        !tx.audit_anchors()
            .update(&anchor(tenant, 99, AnchorState::Failed))
            .await
            .unwrap()
    );
    let newest = tx.audit_anchors().newest(tenant).await.unwrap().unwrap();
    assert_eq!(newest.checkpoint_seq, 15);

    let first = tx
        .audit_anchors()
        .list(tenant, &PageRequest::first(2))
        .await
        .unwrap();
    let seqs: Vec<i64> = first.items.iter().map(|a| a.checkpoint_seq).collect();
    assert_eq!(seqs, [15, 10]);
    let rest = tx
        .audit_anchors()
        .list(tenant, &PageRequest::after(first.next.unwrap(), 2))
        .await
        .unwrap();
    let seqs: Vec<i64> = rest.items.iter().map(|a| a.checkpoint_seq).collect();
    assert_eq!(seqs, [5]);
    assert!(rest.next.is_none());
}

/// Anchoring over Postgres with a free gateway (the credits ledger is W2-ARCHIVE's adapter).
struct Anchoring {
    ports: AnchorPorts,
    arweave: Arc<FakeArweave>,
    clock: Arc<FakeClock>,
    runner: JobRunner,
}

fn anchoring(db: &Database) -> Anchoring {
    let arweave = Arc::new(FakeArweave::default());
    arweave.set_price_per_byte(0);
    let clock = Arc::new(FakeClock::default());
    clock.set(SystemClock.now());
    let uow: Arc<dyn UnitOfWork> = Arc::new(PgUnitOfWork::new(db));
    let ports = AnchorPorts {
        uow: uow.clone(),
        audit: Arc::new(PgAuditLog::new(db)),
        arweave: Some(arweave.clone()),
        clock: clock.clone(),
        ids: Arc::new(UuidV7Ids),
        settings: AnchorSettings {
            confirmations: 1,
            ..AnchorSettings::default()
        },
    };
    let mut registry = JobRegistry::new();
    registry
        .register(Arc::new(AnchorJob::new(ports.clone())), 1)
        .unwrap();
    let runner = JobRunner::new(
        uow,
        clock.clone(),
        Arc::new(registry),
        WorkerSettings {
            worker_id: "w".into(),
            lease: Duration::from_secs(30),
            backoff: Backoff::default(),
        },
    );
    Anchoring {
        ports,
        arweave,
        clock,
        runner,
    }
}

impl Anchoring {
    async fn scan(&self) {
        let lock = FakeSingletonLock::default();
        let mut guard = lock.try_acquire(SCAN_NAME).await.unwrap().unwrap();
        let scan = AnchorScan::new(self.ports.clone());
        scan.tick(guard.as_mut()).await.unwrap();
    }

    async fn run_due(&self) {
        while let Some(job) = self.runner.claim().await.unwrap() {
            let finished = self.runner.run_claimed(&job).await.unwrap();
            assert_eq!(finished, Finished::Succeeded, "{job:?}");
        }
    }

    /// Scans, uploads, mines and confirms: the newest checkpoint ends up anchored.
    async fn anchor_newest(&self) {
        self.scan().await;
        self.run_due().await;
        for submission in self.arweave.submissions() {
            self.arweave.confirm(&submission, 1);
        }
        self.clock.advance(Duration::from_mins(1));
        self.run_due().await;
    }

    async fn verify(&self, tenant: TenantId) -> rustdrive_application::audit::AnchorReport {
        let uow = &*self.ports.uow;
        let report = anchor_step(uow, &*self.ports.audit, Some(&*self.arweave), tenant, None);
        report.await.unwrap().expect("anchoring is enabled")
    }
}

async fn enable(db: &Database, tenant: TenantId) {
    let mut tx = PgUnitOfWork::new(db).begin().await.unwrap();
    let on = AnchoringSettings {
        enabled: true,
        ..AnchoringSettings::disabled(tenant)
    };
    tx.anchoring_settings().put(&on).await.unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn a_checkpoint_is_anchored_and_verified_against_the_gateway() {
    let Some(db) = fresh_db().await else { return };
    let tenant = seed_tenant(&db, 0xA).await;
    chain(&db, tenant, 12).await;
    enable(&db, tenant).await;
    let a = anchoring(&db);
    a.anchor_newest().await;

    let mut tx = PgUnitOfWork::new(&db).begin().await.unwrap();
    let anchored = tx.audit_anchors().newest(tenant).await.unwrap().unwrap();
    drop(tx);
    assert_eq!(anchored.checkpoint_seq, 10);
    assert_eq!(anchored.state, AnchorState::Confirmed);
    assert_eq!(anchored.item_id.as_ref(), Some(&a.arweave.items()[0].id));
    let body: serde_json::Value = serde_json::from_slice(&a.arweave.items()[0].data).unwrap();
    let checkpoint = &a.ports.audit.checkpoints(tenant, 10).await.unwrap()[0];
    let hex: String = checkpoint
        .entry_hash
        .iter()
        .fold(String::new(), |mut out, b| {
            use std::fmt::Write as _;
            let _ = write!(out, "{b:02x}");
            out
        });
    assert_eq!(body["headHash"], hex);

    let report = a.verify(tenant).await;
    assert_eq!(report.status(), AnchorStatus::Ok, "{report:?}");
    assert_eq!(report.checked, 1);

    // Deleting the local rows hides nothing: anchors are found on the gateway.
    execute_all(&db, &["DELETE FROM audit_anchors"]).await;
    let report = a.verify(tenant).await;
    assert_eq!(report.status(), AnchorStatus::Ok);
    assert_eq!(report.checked, 1);
}

#[tokio::test]
async fn a_checkpoint_rewritten_after_its_anchor_fails_naming_its_seq() {
    let Some(db) = fresh_db().await else { return };
    let tenant = seed_tenant(&db, 0xA).await;
    chain(&db, tenant, 7).await;
    enable(&db, tenant).await;
    let a = anchoring(&db);
    a.anchor_newest().await;
    assert_eq!(a.verify(tenant).await.status(), AnchorStatus::Ok);

    // Only the table owner can do this, with the append-only triggers disabled.
    execute_all(
        &db,
        &[
            "ALTER TABLE audit_checkpoints DISABLE TRIGGER USER",
            "UPDATE audit_checkpoints SET entry_hash = sha256(entry_hash) WHERE seq = 5",
            "ALTER TABLE audit_checkpoints ENABLE TRIGGER USER",
        ],
    )
    .await;
    let report = a.verify(tenant).await;
    assert_eq!(report.status(), AnchorStatus::Failed);
    assert_eq!(report.mismatched, [5]);

    // Deleting the checkpoint instead is caught the same way.
    execute_all(
        &db,
        &[
            "ALTER TABLE audit_checkpoints DISABLE TRIGGER USER",
            "DELETE FROM audit_checkpoints WHERE seq = 5",
            "ALTER TABLE audit_checkpoints ENABLE TRIGGER USER",
        ],
    )
    .await;
    assert_eq!(a.verify(tenant).await.mismatched, [5]);
}

async fn queued_anchor_jobs(db: &Database) -> i64 {
    let sql = "SELECT count(*) FROM jobs WHERE kind = 'audit.anchor' AND state = 'queued'";
    sqlx::query_scalar(sql).fetch_one(db.pool()).await.unwrap()
}

#[tokio::test]
async fn a_submitted_anchor_whose_polls_died_is_polled_again() {
    let Some(db) = fresh_db().await else { return };
    let tenant = seed_tenant(&db, 0xA).await;
    chain(&db, tenant, 5).await;
    enable(&db, tenant).await;
    let a = anchoring(&db);
    a.scan().await;
    a.run_due().await;
    assert_eq!(queued_anchor_jobs(&db).await, 1, "the first poll");
    a.scan().await;
    assert_eq!(
        queued_anchor_jobs(&db).await,
        1,
        "a queued poll is left alone"
    );

    // The poll dead-letters.
    execute_all(
        &db,
        &["UPDATE jobs SET state = 'dead' WHERE kind = 'audit.anchor' AND state = 'queued'"],
    )
    .await;
    a.scan().await;
    a.scan().await;
    assert_eq!(queued_anchor_jobs(&db).await, 1, "revived once");

    for submission in a.arweave.submissions() {
        a.arweave.confirm(&submission, 1);
    }
    a.run_due().await;
    let mut tx = PgUnitOfWork::new(&db).begin().await.unwrap();
    let anchored = tx.audit_anchors().newest(tenant).await.unwrap().unwrap();
    assert_eq!(anchored.state, AnchorState::Confirmed);
}
