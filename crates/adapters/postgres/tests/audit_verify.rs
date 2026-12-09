//! The `audit.verify` singleton on Postgres (phase 7, S14): progress rows, a chain rewritten in
//! the database, the `audit.verify_failed` event, and progress surviving a restart.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a superuser, or a role allowed to create databases and
//! the audit roles); skipped otherwise. Each test runs in its own fresh database.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use ed25519_dalek::{Signer, SigningKey};
use rustdrive_application::audit::{
    AuditVerifyProgress, AuditWriter, Broken, CheckpointPolicy, FailureReason, PeriodicVerify,
    PeriodicVerifyPorts, VerifyFailures, VerifyPolicy, VerifyProgress, VerifyStatus,
    WriterSettings,
};
use rustdrive_application::fakes::{FakeKms, FakeSingletonLock};
use rustdrive_application::jobs::SingletonTask;
use rustdrive_application::ports::audit_log::{
    AuditEntry, ChainHead, Checkpoint, PendingEvent, UnsignedHead,
};
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::kms::{KeyMaterial, KmsKeyId};
use rustdrive_application::ports::page::{Page, PageRequest};
use rustdrive_application::ports::singleton_lock::SingletonGuard;
use rustdrive_application::ports::{AuditLog, Kms, SingletonLock};
use rustdrive_application::{AppError, UnitOfWork};
use rustdrive_domain::{EventKind, NewEvent, SubjectId, TenantId};
use rustdrive_postgres::{
    Database, DbSettings, PgAuditLog, PgAuditVerifyProgress, PgUnitOfWork, ReplicaPool,
};
use sqlx::Connection;
use uuid::Uuid;

const KEY: &str = "audit-key";

/// A fresh database, dropped again when the test ends (pass or fail).
struct TestDb {
    db: Database,
    url: String,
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

fn connect(url: &str) -> Database {
    Database::connect_lazy(&DbSettings {
        url: url.to_owned(),
        max_connections: 5,
    })
    .unwrap()
}

async fn fresh_db() -> Option<TestDb> {
    let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
    Some(fresh_db_on(admin_url).await)
}

/// A fresh, migrated database on the server `admin_url` names.
async fn fresh_db_on(admin_url: String) -> TestDb {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let name = format!(
        "rd_test_audit_verify_{}_{}_{}",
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
    let url = format!("{base}/{name}");
    let db = TestDb {
        db: connect(&url),
        url,
        admin_url,
        name,
    };
    db.migrate().await.unwrap();
    db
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

async fn execute_all(db: &Database, statements: &[&str]) {
    let mut conn = db.pool().acquire().await.unwrap();
    for sql in statements {
        sqlx::query(sqlx::AssertSqlSafe(*sql))
            .execute(&mut *conn)
            .await
            .unwrap();
    }
}

/// A KMS that really signs with Ed25519 (`FakeKms` does not), so checkpoints verify.
#[derive(Debug)]
struct Ed25519Kms(SigningKey);

#[async_trait]
impl Kms for Ed25519Kms {
    async fn wrap(&self, key: &KmsKeyId, plaintext: &KeyMaterial) -> Result<Vec<u8>, AppError> {
        FakeKms.wrap(key, plaintext).await
    }

    async fn unwrap(&self, key: &KmsKeyId, wrapped: &[u8]) -> Result<KeyMaterial, AppError> {
        FakeKms.unwrap(key, wrapped).await
    }

    async fn random(&self, len: usize) -> Result<KeyMaterial, AppError> {
        FakeKms.random(len).await
    }

    async fn sign(&self, _key: &KmsKeyId, message: &[u8]) -> Result<Vec<u8>, AppError> {
        Ok(self.0.sign(message).to_bytes().to_vec())
    }

    async fn public_key(&self, _key: &KmsKeyId) -> Result<Vec<u8>, AppError> {
        Ok(self.0.verifying_key().to_bytes().to_vec())
    }
}

fn kms() -> Arc<Ed25519Kms> {
    Arc::new(Ed25519Kms(SigningKey::from_bytes(&[7; 32])))
}

fn writer_settings() -> WriterSettings {
    WriterSettings {
        batch: 5,
        checkpoints: CheckpointPolicy {
            every_entries: 5,
            every: Duration::from_hours(1),
        },
        signing_key: KmsKeyId(KEY.into()),
    }
}

/// Commits `n` audited events of `tenant` and chains them.
async fn chain(db: &Database, tenant: TenantId, n: usize) {
    for i in 0..n {
        let event = NewEvent::new(tenant, EventKind::AuthzDenied, Some(SubjectId::new("eve")))
            .field("target", format!("n-{i}"));
        let mut tx = PgUnitOfWork::new(db).begin().await.unwrap();
        tx.events().append(&event).await.unwrap();
        tx.commit().await.unwrap();
    }
    let writer = AuditWriter::new(
        Arc::new(PgAuditLog::new(db)),
        Arc::new(FakeSingletonLock::default()),
        kms(),
        Arc::new(SystemClock),
        writer_settings(),
    );
    while writer.tick().await.unwrap().appended > 0 {}
}

#[derive(Debug, Default)]
struct CountedFailures(Mutex<Vec<FailureReason>>);

impl CountedFailures {
    fn seen(&self) -> Vec<FailureReason> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl VerifyFailures for CountedFailures {
    fn failed(&self, _tenant: TenantId, broken: &Broken) {
        let mut seen = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        seen.push(broken.reason);
    }

    fn unverified(&self, tenant: TenantId, error: &AppError) {
        panic!("tenant {tenant} could not be verified: {error}");
    }
}

/// The singleton over `db`, as one worker process builds it.
fn verifier(db: &Database, failures: Arc<CountedFailures>) -> PeriodicVerify {
    let s = writer_settings();
    PeriodicVerify::new(PeriodicVerifyPorts {
        audit: Arc::new(PgAuditLog::new(db)),
        kms: kms(),
        uow: Arc::new(PgUnitOfWork::new(db)),
        progress: Arc::new(PgAuditVerifyProgress::new(db)),
        failures,
        clock: Arc::new(SystemClock),
        policy: VerifyPolicy::for_writer(s.checkpoints, s.batch, [KEY.to_owned()]),
    })
}

async fn tick(task: &PeriodicVerify) {
    let lock = FakeSingletonLock::default();
    let mut guard: Box<dyn SingletonGuard> = lock.try_acquire(task.name()).await.unwrap().unwrap();
    task.tick(&mut *guard).await.unwrap();
}

async fn progress_of(db: &Database, tenant: TenantId) -> VerifyProgress {
    let all = PgAuditVerifyProgress::new(db).all().await.unwrap();
    all.into_iter().find(|p| p.tenant == tenant).unwrap()
}

/// `(kind, audited, payload)` of every `audit.verify_failed` event.
async fn failed_events(db: &Database) -> Vec<(Uuid, bool, serde_json::Value)> {
    sqlx::query_as(
        "SELECT tenant_id, audited, payload FROM events
         WHERE kind = 'audit.verify_failed' ORDER BY seq",
    )
    .fetch_all(db.pool())
    .await
    .unwrap()
}

#[tokio::test]
async fn progress_rows_round_trip_and_tenants_without_one_start_at_zero() {
    let Some(db) = fresh_db().await else { return };
    let (a, b) = (seed_tenant(&db, 0xA).await, seed_tenant(&db, 0xB).await);
    let repo = PgAuditVerifyProgress::new(&db);
    assert_eq!(
        repo.all().await.unwrap(),
        [VerifyProgress::start(a), VerifyProgress::start(b)]
    );

    let at = time::OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap();
    let ok = VerifyProgress {
        tenant: a,
        verified_seq: 10,
        verified_hash: Some(vec![1; 32]),
        verified_at: Some(at),
        status: VerifyStatus::Ok,
    };
    repo.save(&ok).await.unwrap();
    let failed = VerifyProgress {
        status: VerifyStatus::Failed {
            seq: 12,
            reason: FailureReason::Checkpoint,
        },
        ..ok.clone()
    };
    repo.save(&failed).await.unwrap();
    let all = repo.all().await.unwrap();
    assert_eq!(all, [failed, VerifyProgress::start(b)]);

    // Back to ok clears the failure columns (the table's checks require it).
    repo.save(&ok).await.unwrap();
    assert_eq!(progress_of(&db, a).await, ok);
}

#[tokio::test]
async fn the_api_role_writes_progress() {
    let Some(db) = fresh_db().await else { return };
    let granted: bool = sqlx::query_scalar(
        "SELECT has_table_privilege('rustdrive_api', 'audit_verify_progress',
                                    'SELECT, INSERT, UPDATE')",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert!(granted);
}

#[tokio::test]
async fn a_chain_rewritten_in_the_database_counts_a_hash_failure_and_writes_the_event() {
    let Some(db) = fresh_db().await else { return };
    let tenant = seed_tenant(&db, 0xA).await;
    chain(&db, tenant, 12).await;
    let failures = Arc::new(CountedFailures::default());
    tick(&verifier(&db, failures.clone())).await;
    let first = progress_of(&db, tenant).await;
    assert_eq!(first.status, VerifyStatus::Ok);
    assert_eq!(first.verified_seq, 10, "the newest checkpoint verified");

    // New entries arrive, and one of them is then edited by someone able to disable the
    // triggers (the phase-1 tamper path).
    chain(&db, tenant, 4).await;
    execute_all(
        &db,
        &[
            "ALTER TABLE audit_log DISABLE TRIGGER audit_log_immutable",
            r#"UPDATE audit_log SET payload = payload || '{"target":"n-other"}' WHERE seq = 13"#,
            "ALTER TABLE audit_log ENABLE TRIGGER audit_log_immutable",
        ],
    )
    .await;
    tick(&verifier(&db, failures.clone())).await;

    assert_eq!(failures.seen(), [FailureReason::Hash]);
    let p = progress_of(&db, tenant).await;
    let expected = VerifyStatus::Failed {
        seq: 13,
        reason: FailureReason::Hash,
    };
    assert_eq!(p.status, expected);
    assert_eq!(p.verified_seq, 10, "the position stays before the failure");
    let events = failed_events(&db).await;
    assert_eq!(events.len(), 1);
    let (event_tenant, audited, payload) = &events[0];
    assert_eq!(*event_tenant, tenant.as_uuid());
    assert!(*audited, "audit.verify_failed is audited");
    assert_eq!(payload["seq"], 13);
    assert_eq!(payload["reason"], "hash");

    // A restarted worker reads the failure back: it counts again, writes no second event.
    tick(&verifier(&connect(&db.url), failures.clone())).await;
    assert_eq!(failures.seen(), [FailureReason::Hash, FailureReason::Hash]);
    assert_eq!(failed_events(&db).await.len(), 1);
}

#[tokio::test]
async fn progress_survives_a_restart_and_the_next_run_starts_there() {
    let Some(db) = fresh_db().await else { return };
    let tenant = seed_tenant(&db, 0xA).await;
    chain(&db, tenant, 10).await;
    let failures = Arc::new(CountedFailures::default());
    tick(&verifier(&db, failures.clone())).await;
    assert_eq!(progress_of(&db, tenant).await.verified_seq, 10);

    // A restarted process starts with a full sweep, then resumes from the recorded position:
    // an entry edited before it is not read again by its incremental runs.
    let restarted = connect(&db.url);
    let task = verifier(&restarted, failures.clone());
    chain(&db, tenant, 5).await;
    tick(&task).await;
    assert_eq!(progress_of(&restarted, tenant).await.verified_seq, 15);
    edit_payload(&db, 3).await;
    chain(&db, tenant, 5).await;
    tick(&task).await;
    let p = progress_of(&restarted, tenant).await;
    assert_eq!(p.status, VerifyStatus::Ok);
    assert_eq!(p.verified_seq, 20);
    assert_eq!(failures.seen(), []);

    // The next process's full sweep finds it.
    tick(&verifier(&connect(&db.url), failures.clone())).await;
    let expected = VerifyStatus::Failed {
        seq: 3,
        reason: FailureReason::Hash,
    };
    assert_eq!(progress_of(&db, tenant).await.status, expected);
    assert_eq!(failures.seen(), [FailureReason::Hash]);
}

#[tokio::test]
async fn a_position_rewritten_in_the_table_to_an_unsigned_entry_fails() {
    let Some(db) = fresh_db().await else { return };
    let tenant = seed_tenant(&db, 0xA).await;
    chain(&db, tenant, 12).await;
    let failures = Arc::new(CountedFailures::default());
    let task = verifier(&db, failures.clone());
    tick(&task).await;
    assert_eq!(progress_of(&db, tenant).await.verified_seq, 10);

    // Whoever can write the table (the API role) moves the position to the unsigned head,
    // with its real hash: no checkpoint signs it.
    execute_all(
        &db,
        &["UPDATE audit_verify_progress
           SET verified_seq = 12,
               verified_hash = (SELECT entry_hash FROM audit_log WHERE seq = 12)"],
    )
    .await;
    tick(&task).await;
    let expected = VerifyStatus::Failed {
        seq: 12,
        reason: FailureReason::Checkpoint,
    };
    assert_eq!(progress_of(&db, tenant).await.status, expected);
    assert_eq!(failures.seen(), [FailureReason::Checkpoint]);
    assert_eq!(failed_events(&db).await.len(), 1);
}

/// Edits entry `seq`'s payload without fixing its hash, as the table owner can.
async fn edit_payload(db: &Database, seq: i64) {
    let update = format!(
        r#"UPDATE audit_log SET payload = payload || '{{"target":"n-other"}}' WHERE seq = {seq}"#
    );
    execute_all(
        db,
        &[
            "ALTER TABLE audit_log DISABLE TRIGGER audit_log_immutable",
            update.as_str(),
            "ALTER TABLE audit_log ENABLE TRIGGER audit_log_immutable",
        ],
    )
    .await;
}

/// An [`AuditLog`] that counts the chain reads it serves.
#[derive(Debug)]
struct Counted {
    inner: PgAuditLog,
    reads: AtomicUsize,
}

impl Counted {
    fn new(inner: PgAuditLog) -> Arc<Self> {
        Arc::new(Self {
            inner,
            reads: AtomicUsize::new(0),
        })
    }

    fn take(&self) -> usize {
        self.reads.swap(0, Ordering::SeqCst)
    }
}

#[async_trait]
impl AuditLog for Counted {
    async fn pending_events(&self, limit: u16) -> Result<Vec<PendingEvent>, AppError> {
        self.inner.pending_events(limit).await
    }

    async fn head(&self, tenant: TenantId) -> Result<Option<ChainHead>, AppError> {
        self.inner.head(tenant).await
    }

    async fn append(&self, entries: &[AuditEntry]) -> Result<(), AppError> {
        self.inner.append(entries).await
    }

    async fn entries(
        &self,
        tenant: TenantId,
        from: i64,
        page: &PageRequest,
    ) -> Result<Page<AuditEntry>, AppError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.inner.entries(tenant, from, page).await
    }

    async fn add_checkpoint(&self, checkpoint: &Checkpoint) -> Result<(), AppError> {
        self.inner.add_checkpoint(checkpoint).await
    }

    async fn unsigned_heads(&self) -> Result<Vec<UnsignedHead>, AppError> {
        self.inner.unsigned_heads().await
    }

    async fn checkpoints(&self, tenant: TenantId, from: i64) -> Result<Vec<Checkpoint>, AppError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.inner.checkpoints(tenant, from).await
    }
}

/// Task 1.9: with the pair of `deploy/compose.replica.yaml` (`RUSTDRIVE_TEST_REPLICA_PRIMARY_URL`
/// and `RUSTDRIVE_TEST_REPLICA_URL`, a replica applying WAL two seconds late), `audit.verify`
/// reads the chain on the replica. While the replica has not replayed the recorded position
/// yet, the primary decides and nothing fails; once it has, the replica alone serves the run,
/// and every chain verifies.
#[tokio::test]
async fn a_run_against_the_delayed_replica_verifies_every_chain() {
    let (Ok(primary_url), Ok(replica_url)) = (
        std::env::var("RUSTDRIVE_TEST_REPLICA_PRIMARY_URL"),
        std::env::var("RUSTDRIVE_TEST_REPLICA_URL"),
    ) else {
        eprintln!("skipped: RUSTDRIVE_TEST_REPLICA_PRIMARY_URL and RUSTDRIVE_TEST_REPLICA_URL");
        return;
    };
    let db = fresh_db_on(primary_url).await;
    let (a, b) = (seed_tenant(&db, 0xA).await, seed_tenant(&db, 0xB).await);
    chain(&db, a, 12).await;
    chain(&db, b, 7).await;
    let failures = Arc::new(CountedFailures::default());
    tick(&verifier(&db, failures.clone())).await;

    let (base, _) = replica_url.rsplit_once('/').unwrap();
    let settings = DbSettings {
        url: format!("{base}/{}", db.name),
        max_connections: 2,
    };
    let replica = ReplicaPool::connect_lazy(&settings, Duration::from_millis(200)).unwrap();
    let on_primary = Counted::new(PgAuditLog::new(&db));
    let on_replica = Counted::new(PgAuditLog::on_replica(&replica));
    let s = writer_settings();
    let task = PeriodicVerify::new(PeriodicVerifyPorts {
        audit: on_primary.clone(),
        kms: kms(),
        uow: Arc::new(PgUnitOfWork::new(&db)),
        progress: Arc::new(PgAuditVerifyProgress::new(&db)),
        failures: failures.clone(),
        clock: Arc::new(SystemClock),
        policy: VerifyPolicy::for_writer(s.checkpoints, s.batch, [KEY.to_owned()]),
    })
    .reading_from(on_replica.clone());

    // Just written and just recorded as the position (a run on the primary): the replica,
    // two seconds behind, has neither the new entries nor the position's checkpoint yet.
    chain(&db, a, 8).await;
    tick(&verifier(&db, failures.clone())).await;
    tick(&task).await;
    assert!(on_replica.take() > 0, "the replica is read first");
    assert!(
        on_primary.take() > 0,
        "the primary decides while the replica is behind"
    );
    assert_eq!(progress_of(&db, a).await.status, VerifyStatus::Ok);
    assert_eq!(failures.seen(), [], "lag is no failure");

    // Caught up (it has replayed the positions that run recorded), the replica serves the
    // whole run.
    let position = progress_of(&db, a).await.verified_seq;
    let replayed = "SELECT verified_seq FROM audit_verify_progress WHERE tenant_id = $1";
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let seen: Option<i64> = sqlx::query_scalar(replayed)
            .bind(a.as_uuid())
            .fetch_one(replica.pool())
            .await
            .ok();
        if seen == Some(position) {
            break;
        }
    }
    tick(&task).await;
    assert!(on_replica.take() > 0);
    assert_eq!(
        on_primary.take(),
        0,
        "nothing left for the primary to confirm"
    );
    for tenant in [a, b] {
        let signed: i64 =
            sqlx::query_scalar("SELECT max(seq) FROM audit_checkpoints WHERE tenant_id = $1")
                .bind(tenant.as_uuid())
                .fetch_one(db.pool())
                .await
                .unwrap();
        let p = progress_of(&db, tenant).await;
        assert_eq!(p.status, VerifyStatus::Ok);
        assert_eq!(p.verified_seq, signed, "the newest checkpoint of {tenant}");
    }
    assert_eq!(failures.seen(), []);
    assert_eq!(failed_events(&db).await.len(), 0);
}
