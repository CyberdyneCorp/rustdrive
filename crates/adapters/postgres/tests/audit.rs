//! The Postgres audit log: chain writer, roles and triggers, tamper detection.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a superuser, or a role allowed to create databases and
//! the two audit roles); skipped otherwise. Each test runs in its own fresh database.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::audit::{
    AuditWriter, CheckpointPolicy, VerifyPolicy, VerifyReport, WriterSettings, verify_chain,
};
use rustdrive_application::fakes::{FakeKms, FakeSingletonLock};
use rustdrive_application::ports::audit_log::AuditEntry;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::ports::{AuditLog, Clock};
use rustdrive_application::{ErrorCode, UnitOfWork};
use rustdrive_domain::{EventKind, EventSeq, NewEvent, SubjectId, TenantId};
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
        "rd_test_audit_{}_{}_{}",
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

fn denial(tenant: TenantId, n: usize) -> NewEvent {
    NewEvent::new(tenant, EventKind::AuthzDenied, Some(SubjectId::new("eve")))
        .field("target_kind", "node")
        .field("target", format!("n-{n}"))
}

/// Commits one event in its own transaction.
async fn commit_event(db: &Database, event: &NewEvent) -> EventSeq {
    let mut tx = PgUnitOfWork::new(db).begin().await.unwrap();
    let seq = tx.events().append(event).await.unwrap();
    tx.commit().await.unwrap();
    seq
}

fn settings(every_entries: u64) -> WriterSettings {
    WriterSettings {
        batch: 7,
        checkpoints: CheckpointPolicy {
            every_entries,
            every: Duration::from_hours(1),
        },
        signing_key: KmsKeyId("audit-key".into()),
    }
}

fn writer(db: &Database, lock: FakeSingletonLock, every_entries: u64) -> AuditWriter {
    AuditWriter::new(
        Arc::new(PgAuditLog::new(db)),
        Arc::new(lock),
        Arc::new(FakeKms),
        Arc::new(SystemClock),
        settings(every_entries),
    )
}

/// Verifies with the bounds of a writer that checkpoints every `every_entries` entries.
async fn verify(log: &PgAuditLog, tenant: TenantId, every_entries: u64) -> VerifyReport {
    let s = settings(every_entries);
    let policy = VerifyPolicy::for_writer(s.checkpoints, s.batch, [s.signing_key.0]);
    verify_chain(log, &FakeKms, &policy, tenant, 1, SystemClock.now())
        .await
        .unwrap()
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

async fn pending_rows(db: &Database) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM audit_pending")
        .fetch_one(db.pool())
        .await
        .unwrap()
}

async fn all_entries(log: &PgAuditLog, tenant: TenantId) -> Vec<AuditEntry> {
    let mut out = Vec::new();
    let mut page = PageRequest::first(50);
    loop {
        let batch = log.entries(tenant, 1, &page).await.unwrap();
        out.extend(batch.items);
        match batch.next {
            Some(c) => page = PageRequest::after(c, 50),
            None => return out,
        }
    }
}

async fn assert_chain_ok(log: &PgAuditLog, tenant: TenantId, expected: usize) {
    let entries = all_entries(log, tenant).await;
    let seqs: Vec<i64> = entries.iter().map(|e| e.seq).collect();
    let want: Vec<i64> = (1..=i64::try_from(expected).unwrap()).collect();
    assert_eq!(seqs, want, "contiguous sequence numbers");
    let report = verify(log, tenant, 1000).await;
    assert!(report.ok(), "{report:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_producers_and_racing_writers_keep_chains_contiguous() {
    let Some(db) = fresh_db().await else { return };
    let tenants = [seed_tenant(&db, 0xA).await, seed_tenant(&db, 0xB).await];
    let mut tasks = tokio::task::JoinSet::new();
    for node in 0..4_usize {
        let db = db.clone();
        // Separate locks: the writers race as if leader election had failed, and the
        // database alone must keep each chain free of gaps and forks.
        let w = writer(&db, FakeSingletonLock::default(), 1000);
        tasks.spawn(async move {
            for i in 0..25 {
                commit_event(&db, &denial(tenants[(node + i) % 2], i)).await;
                let _ = w.tick().await;
            }
        });
    }
    while let Some(done) = tasks.join_next().await {
        done.unwrap();
    }
    writer(&db, FakeSingletonLock::default(), 1000)
        .tick()
        .await
        .unwrap();

    let log = PgAuditLog::new(&db);
    assert_chain_ok(&log, tenants[0], 50).await;
    assert_chain_ok(&log, tenants[1], 50).await;
    let chained: i64 = sqlx::query_scalar("SELECT count(DISTINCT event_seq) FROM audit_log")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(chained, 100, "every audited event chained exactly once");
    assert_eq!(
        pending_rows(&db).await,
        0,
        "the queue drains with the appends"
    );
}

#[tokio::test]
async fn rolled_back_actions_leave_no_entry_and_late_commits_are_not_skipped() {
    let Some(db) = fresh_db().await else { return };
    let tenant = seed_tenant(&db, 0xA).await;
    let uow = PgUnitOfWork::new(&db);
    let w = writer(&db, FakeSingletonLock::default(), 1000);

    let mut rolled_back = uow.begin().await.unwrap();
    rolled_back
        .events()
        .append(&denial(tenant, 0))
        .await
        .unwrap();
    rolled_back.rollback().await.unwrap();

    // `slow` takes a lower sequence number but commits after `fast`.
    let mut slow = uow.begin().await.unwrap();
    let slow_seq = slow.events().append(&denial(tenant, 1)).await.unwrap();
    let fast_seq = commit_event(&db, &denial(tenant, 2)).await;
    assert!(slow_seq < fast_seq);
    let not_audited = NewEvent::new(tenant, EventKind::FileCreated, None);
    commit_event(&db, &not_audited).await;

    assert_eq!(w.tick().await.unwrap().appended, 1);
    slow.commit().await.unwrap();
    assert_eq!(w.tick().await.unwrap().appended, 1);
    assert_eq!(w.tick().await.unwrap().appended, 0);

    let log = PgAuditLog::new(&db);
    let event_seqs: Vec<_> = all_entries(&log, tenant)
        .await
        .iter()
        .map(|e| e.event_seq)
        .collect();
    assert_eq!(event_seqs, [fast_seq, slow_seq]);
    assert_chain_ok(&log, tenant, 2).await;
    assert_eq!(pending_rows(&db).await, 0);
}

#[tokio::test]
async fn an_unknown_kind_or_odd_payload_does_not_stall_the_writer() {
    // Regression: one event the writer could not parse used to fail every tick.
    let Some(db) = fresh_db().await else { return };
    let tenant = seed_tenant(&db, 0xA).await;
    sqlx::query(
        "INSERT INTO events (tenant_id, kind, payload, audited)
         VALUES ($1, 'kind.from_a_newer_node', '[1, 2]', true)",
    )
    .bind(tenant.as_uuid())
    .execute(db.pool())
    .await
    .unwrap();
    commit_event(&db, &denial(tenant, 1)).await;

    let report = writer(&db, FakeSingletonLock::default(), 1000)
        .tick()
        .await
        .unwrap();
    assert_eq!(report.appended, 2);
    let log = PgAuditLog::new(&db);
    let first = all_entries(&log, tenant).await.remove(0);
    assert_eq!(first.action, "kind.from_a_newer_node");
    assert_eq!(first.payload["value"], serde_json::json!([1, 2]));
    assert_chain_ok(&log, tenant, 2).await;
}

#[tokio::test]
async fn the_writer_skips_moved_in_and_imported_events() {
    // A tenant move copies events the source shard already chained: neither the rows it marks
    // `moved_in` nor anything inserted under `rustdrive.tenant_import` may be chained again.
    let Some(db) = fresh_db().await else { return };
    let tenant = seed_tenant(&db, 0xA).await;
    let insert = "INSERT INTO events (tenant_id, kind, audited, moved_in)
                  VALUES ($1, 'authz.denied', true, $2)";
    sqlx::query(insert)
        .bind(tenant.as_uuid())
        .bind(true)
        .execute(db.pool())
        .await
        .unwrap();
    let mut import = db.pool().begin().await.unwrap();
    sqlx::query("SELECT set_config('rustdrive.tenant_import', 'on', true)")
        .execute(&mut *import)
        .await
        .unwrap();
    sqlx::query(insert)
        .bind(tenant.as_uuid())
        .bind(false)
        .execute(&mut *import)
        .await
        .unwrap();
    import.commit().await.unwrap();
    assert_eq!(pending_rows(&db).await, 0, "nothing imported is queued");

    let local = commit_event(&db, &denial(tenant, 1)).await;
    let report = writer(&db, FakeSingletonLock::default(), 1000)
        .tick()
        .await
        .unwrap();
    assert_eq!(report.appended, 1);
    let log = PgAuditLog::new(&db);
    let chained: Vec<_> = all_entries(&log, tenant)
        .await
        .iter()
        .map(|e| e.event_seq)
        .collect();
    assert_eq!(chained, [local]);
    assert_chain_ok(&log, tenant, 1).await;
    assert_eq!(pending_rows(&db).await, 0);
}

/// Runs `sql` on a connection acting as `role`; returns the SQLSTATE of the failure.
async fn as_role(db: &Database, role: &str, sql: &str) -> Result<(), String> {
    let mut conn = db.pool().acquire().await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("SET ROLE {role}")))
        .execute(&mut *conn)
        .await
        .unwrap();
    let result = sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(&mut *conn)
        .await;
    sqlx::query("RESET ROLE").execute(&mut *conn).await.unwrap();
    result.map(|_| ()).map_err(|e| {
        e.as_database_error()
            .and_then(sqlx::error::DatabaseError::code)
            .map_or_else(|| e.to_string(), std::borrow::Cow::into_owned)
    })
}

#[tokio::test]
async fn only_the_writer_role_appends_and_nobody_rewrites() {
    let Some(db) = fresh_db().await else { return };
    let tenant = seed_tenant(&db, 0xA).await;
    commit_event(&db, &denial(tenant, 0)).await;
    writer(&db, FakeSingletonLock::default(), 1)
        .tick()
        .await
        .unwrap();
    let denied = Err("42501".to_owned());

    let update = "UPDATE audit_log SET action = 'x'";
    let delete = "DELETE FROM audit_log";
    let insert =
        "INSERT INTO audit_log (tenant_id, seq, event_seq, prev_hash, entry_hash, action, at)
                  SELECT tenant_id, 2, 999, entry_hash, entry_hash, 'x', now() FROM audit_log";
    for sql in [
        update,
        delete,
        insert,
        "DELETE FROM audit_checkpoints",
        "SELECT * FROM audit_pending",
        "INSERT INTO audit_pending VALUES (12345)",
        "DELETE FROM audit_pending",
    ] {
        assert_eq!(as_role(&db, "rustdrive_api", sql).await, denied, "{sql}");
    }
    assert_eq!(
        as_role(&db, "rustdrive_api", "SELECT * FROM audit_log").await,
        Ok(())
    );
    assert_eq!(
        as_role(&db, "rustdrive_api", "UPDATE events SET payload = '{}'").await,
        Ok(()),
        "the API role keeps its access to the other tables"
    );
    let audited_event = format!(
        "INSERT INTO events (tenant_id, kind, audited) VALUES ('{tenant}', 'authz.denied', true)"
    );
    assert_eq!(
        as_role(&db, "rustdrive_api", &audited_event).await,
        Ok(()),
        "the queue trigger runs with its owner's rights"
    );
    assert_eq!(pending_rows(&db).await, 1);
    for sql in ["SELECT * FROM audit_pending", "DELETE FROM audit_pending"] {
        assert_eq!(as_role(&db, "rustdrive_audit_writer", sql).await, Ok(()));
    }
    for sql in [update, delete, "TRUNCATE audit_log CASCADE"] {
        assert_eq!(
            as_role(&db, "rustdrive_audit_writer", sql).await,
            denied,
            "{sql}"
        );
    }
    assert_eq!(as_role(&db, "rustdrive_audit_writer", insert).await, Ok(()));

    // The owner (here a superuser) is stopped by the triggers.
    for sql in [update, delete, "UPDATE audit_checkpoints SET seq = seq"] {
        let err = sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(db.pool())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("append-only"), "{sql}: {err}");
    }
}

#[tokio::test]
async fn the_database_refuses_gaps_and_broken_links() {
    let Some(db) = fresh_db().await else { return };
    let tenant = seed_tenant(&db, 0xA).await;
    commit_event(&db, &denial(tenant, 0)).await;
    writer(&db, FakeSingletonLock::default(), 1000)
        .tick()
        .await
        .unwrap();
    let log = PgAuditLog::new(&db);
    let first = all_entries(&log, tenant).await.remove(0);

    let gap = AuditEntry {
        seq: 3,
        event_seq: EventSeq(900),
        prev_hash: first.entry_hash.clone(),
        ..first.clone()
    };
    assert_eq!(
        log.append(&[gap]).await.unwrap_err().code(),
        ErrorCode::Conflict
    );
    let broken = AuditEntry {
        seq: 2,
        event_seq: EventSeq(901),
        prev_hash: vec![9; 32],
        ..first.clone()
    };
    assert_eq!(
        log.append(&[broken]).await.unwrap_err().code(),
        ErrorCode::Conflict
    );
    let fork = AuditEntry {
        event_seq: EventSeq(902),
        ..first
    };
    assert_eq!(
        log.append(&[fork]).await.unwrap_err().code(),
        ErrorCode::Conflict
    );
    assert_eq!(all_entries(&log, tenant).await.len(), 1);
}

#[tokio::test]
async fn a_row_edited_in_the_database_fails_verification_at_its_seq() {
    let Some(db) = fresh_db().await else { return };
    let tenant = seed_tenant(&db, 0xA).await;
    for i in 0..5 {
        commit_event(&db, &denial(tenant, i)).await;
    }
    writer(&db, FakeSingletonLock::default(), 1000)
        .tick()
        .await
        .unwrap();
    let log = PgAuditLog::new(&db);
    assert_chain_ok(&log, tenant, 5).await;

    // Only someone able to disable triggers (a superuser) can edit a row at all.
    let mut conn = db.pool().acquire().await.unwrap();
    for sql in [
        "ALTER TABLE audit_log DISABLE TRIGGER audit_log_immutable",
        r#"UPDATE audit_log SET payload = payload || '{"target":"n-other"}' WHERE seq = 3"#,
        "ALTER TABLE audit_log ENABLE TRIGGER audit_log_immutable",
    ] {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&mut *conn)
            .await
            .unwrap();
    }

    let report = verify(&log, tenant, 1000).await;
    assert_eq!(report.first_failed_seq, Some(3), "{report:?}");
    assert_eq!(report.checked_through, Some(2));
}

#[tokio::test]
async fn a_rehashed_rewrite_without_its_checkpoints_fails_verification() {
    // Regression: an owner who disables the triggers can rehash the chain from an edited
    // entry and delete the checkpoints after it; verification used to pass that chain.
    let Some(db) = fresh_db().await else { return };
    let tenant = seed_tenant(&db, 0xA).await;
    for i in 0..30 {
        commit_event(&db, &denial(tenant, i)).await;
    }
    writer(&db, FakeSingletonLock::default(), 5)
        .tick()
        .await
        .unwrap();
    let log = PgAuditLog::new(&db);
    let signed: Vec<_> = log.checkpoints(tenant, 1).await.unwrap();
    let signed: Vec<_> = signed.iter().map(|c| c.seq).collect();
    assert_eq!(signed, [7, 14, 21, 28], "signed after every batch of 7");

    let mut entries = all_entries(&log, tenant).await;
    let mut prev = entries[1].entry_hash.clone();
    for entry in &mut entries[2..] {
        if entry.seq == 3 {
            entry.actor = Some(SubjectId::new("someone-else"));
        }
        entry.prev_hash = prev;
        entry.entry_hash = rustdrive_application::audit::chain::compute_hash(entry).unwrap();
        prev = entry.entry_hash.clone();
    }
    execute_all(
        &db,
        &[
            "ALTER TABLE audit_log DISABLE TRIGGER USER",
            "ALTER TABLE audit_checkpoints DISABLE TRIGGER USER",
            "DELETE FROM audit_checkpoints WHERE seq >= 3",
            "DELETE FROM audit_log WHERE seq >= 3",
        ],
    )
    .await;
    for entry in &entries[2..] {
        log.append(std::slice::from_ref(entry)).await.unwrap();
    }
    execute_all(
        &db,
        &[
            "ALTER TABLE audit_log ENABLE TRIGGER USER",
            "ALTER TABLE audit_checkpoints ENABLE TRIGGER USER",
        ],
    )
    .await;

    let report = verify(&log, tenant, 5).await;
    assert_eq!(report.first_failed_seq, Some(1), "{report:?}");
    assert!(report.reason.unwrap().contains("no signed checkpoint"));
}

#[tokio::test]
async fn checkpoints_pages_and_tenant_lookup_round_trip() {
    let Some(db) = fresh_db().await else { return };
    let tenant = seed_tenant(&db, 0xA).await;
    for i in 0..5 {
        commit_event(&db, &denial(tenant, i)).await;
    }
    let report = writer(&db, FakeSingletonLock::default(), 2)
        .tick()
        .await
        .unwrap();
    assert_eq!((report.appended, report.checkpoints), (5, 1));

    let log = PgAuditLog::new(&db);
    let checkpoints = log.checkpoints(tenant, 1).await.unwrap();
    assert_eq!(checkpoints.len(), 1);
    assert_eq!(checkpoints[0].seq, 5);
    assert_eq!(checkpoints[0].kms_key_id, "audit-key");
    assert_eq!(log.unsigned_heads().await.unwrap().len(), 0);

    commit_event(&db, &denial(tenant, 9)).await;
    writer(&db, FakeSingletonLock::default(), 1000)
        .tick()
        .await
        .unwrap();
    let unsigned = log.unsigned_heads().await.unwrap();
    assert_eq!(unsigned.len(), 1);
    assert_eq!((unsigned[0].head.seq, unsigned[0].signed_seq), (6, 5));

    let page = log
        .entries(tenant, 2, &PageRequest::first(2))
        .await
        .unwrap();
    assert_eq!(page.items.iter().map(|e| e.seq).collect::<Vec<_>>(), [2, 3]);
    let next = PageRequest::after(page.next.unwrap(), 10);
    let rest = log.entries(tenant, 2, &next).await.unwrap();
    assert_eq!(
        rest.items.iter().map(|e| e.seq).collect::<Vec<_>>(),
        [4, 5, 6]
    );
    assert!(rest.next.is_none());

    assert_eq!(log.resolve_tenant("org-a").await.unwrap(), Some(tenant));
    let by_id = log.resolve_tenant(&tenant.to_string()).await.unwrap();
    assert_eq!(by_id, Some(tenant));
    assert_eq!(log.resolve_tenant("org-none").await.unwrap(), None);
}

async fn set_residency(db: &Database, tenant: TenantId, state: &str) {
    sqlx::query("UPDATE tenant_residency SET state = $2 WHERE tenant_id = $1")
        .bind(tenant.as_uuid())
        .bind(state)
        .execute(db.pool())
        .await
        .unwrap();
}

async fn checkpoint_count(db: &Database, tenant: TenantId) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM audit_checkpoints WHERE tenant_id = $1")
        .bind(tenant.as_uuid())
        .fetch_one(db.pool())
        .await
        .unwrap()
}

/// Phase 9 (online move, `final_sync` after `draining`): the writer completes a fenced
/// tenant's chain (the drain waits for it) but writes no checkpoint of it, since the drain
/// cannot wait for one that falls due by time; once drained, a fenced tenant gets no row from
/// the writer, and its head is signed when it is active again.
#[tokio::test]
async fn a_fenced_tenants_chain_is_completed_but_signed_only_once_active() {
    let Some(db) = fresh_db().await else { return };
    let fenced = seed_tenant(&db, 0xF1).await;
    let active = seed_tenant(&db, 0xF2).await;
    for n in 0..3 {
        commit_event(&db, &denial(fenced, n)).await;
        commit_event(&db, &denial(active, n)).await;
    }
    set_residency(&db, fenced, "fenced").await;
    let w = writer(&db, FakeSingletonLock::default(), 1);
    let report = w.tick().await.unwrap();
    assert_eq!((report.appended, report.checkpoints), (6, 1));
    assert_eq!(checkpoint_count(&db, fenced).await, 0, "fenced: not signed");
    assert_eq!(checkpoint_count(&db, active).await, 1);

    // A head listed before the fence: the shard refuses its checkpoint.
    let log = PgAuditLog::new(&db);
    let head = log.head(fenced).await.unwrap().unwrap();
    let checkpoint = rustdrive_application::ports::audit_log::Checkpoint {
        tenant: fenced,
        seq: head.seq,
        entry_hash: head.hash,
        signature: vec![0; 64],
        kms_key_id: "audit-key".into(),
        at: SystemClock.now(),
    };
    let err = log.add_checkpoint(&checkpoint).await.unwrap_err();
    assert!(err.is(ErrorCode::TenantMoving), "{err:?}");

    // Drained: another tick writes nothing of the fenced tenant.
    let again = w.tick().await.unwrap();
    assert_eq!((again.appended, again.checkpoints), (0, 0));
    assert_eq!(checkpoint_count(&db, fenced).await, 0);

    set_residency(&db, fenced, "active").await;
    let back = w.tick().await.unwrap();
    assert_eq!((back.appended, back.checkpoints), (0, 1));
    let signed: Vec<i64> = log
        .checkpoints(fenced, 1)
        .await
        .unwrap()
        .iter()
        .map(|c| c.seq)
        .collect();
    assert_eq!(signed, [3], "the head, signed once active");
}
