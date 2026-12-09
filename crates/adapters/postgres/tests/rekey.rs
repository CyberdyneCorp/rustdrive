//! The phase-8 re-key of the event log and the audit queue (migrations 1100 to 1104, decision
//! T9): sequence numbers are unique per tenant, so a tenant moved from another shard keeps its
//! numbers, and imported events are never queued for the audit chain again.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a superuser: the tests write `audit_log` directly and
//! one marks an index invalid in the catalog); skipped otherwise. Each test runs in its own
//! fresh database, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_postgres::{Database, DbSettings, MIGRATOR};
use sqlx::Connection;
use sqlx::migrate::Migrator;
use uuid::Uuid;

/// The migrations this stream adds.
const REKEY: [i64; 5] = [1100, 1101, 1102, 1103, 1104];

/// A fresh database without any migration, dropped again when the test ends (pass or fail).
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

async fn empty_db() -> Option<TestDb> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
    let name = format!(
        "rd_test_rekey_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    );
    let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
    // `name` is a fixed prefix plus digits and underscores, so interpolating it is safe.
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut admin)
        .await
        .unwrap();
    let (base, _) = admin_url.rsplit_once('/').unwrap();
    let url = format!("{base}/{name}");
    let db = connect(&url);
    Some(TestDb {
        db,
        url,
        admin_url,
        name,
    })
}

fn connect(url: &str) -> Database {
    Database::connect_lazy(&DbSettings {
        url: url.to_owned(),
        max_connections: 4,
    })
    .unwrap()
}

async fn migrated_db() -> Option<TestDb> {
    let db = empty_db().await?;
    db.migrate().await.unwrap();
    Some(db)
}

/// The versions of this stream among `applied`: later phases add migrations of their own.
fn rekey_of(applied: Vec<i64>) -> Vec<i64> {
    applied.into_iter().filter(|v| REKEY.contains(v)).collect()
}

/// The embedded migrations below `version`: the schema an earlier release left.
fn migrator_before(version: i64) -> Migrator {
    let kept = MIGRATOR.iter().filter(|m| m.version < version).cloned();
    Migrator::with_migrations(kept.collect())
}

async fn seed_tenant(db: &Database) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                              locator_secret_wrapped, object_secret_wrapped)
         VALUES ($1, 'org-' || $2, 'Org', $2, 'k', '\\x00', '\\x00', '\\x00')",
    )
    .bind(id)
    .bind(id.simple().to_string())
    .execute(db.pool())
    .await
    .unwrap();
    id
}

/// Appends an event; `seq` given explicitly, or drawn from the sequence.
async fn insert_event(
    db: &Database,
    tenant: Uuid,
    seq: Option<i64>,
    audited: bool,
) -> Result<i64, String> {
    sqlx::query_scalar(
        "INSERT INTO events (seq, tenant_id, kind, audited)
         VALUES (COALESCE($1, events_next_seq()), $2, 'authz.denied', $3)
         RETURNING seq",
    )
    .bind(seq)
    .bind(tenant)
    .bind(audited)
    .fetch_one(db.pool())
    .await
    .map_err(|e| sqlstate(&e))
}

/// Appends entry `seq` of `tenant`'s chain for event `event_seq`, linked to its predecessor.
async fn insert_entry(db: &Database, tenant: Uuid, seq: i64, event_seq: i64) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO audit_log (tenant_id, seq, event_seq, prev_hash, entry_hash, action, at)
         VALUES ($1, $2, $3,
                 COALESCE((SELECT entry_hash FROM audit_log WHERE tenant_id = $1 AND seq = $2 - 1),
                          decode(repeat('00', 32), 'hex')),
                 sha256(($1::text || $2::text)::bytea), 'authz.denied', now())",
    )
    .bind(tenant)
    .bind(seq)
    .bind(event_seq)
    .execute(db.pool())
    .await
    .map(|_| ())
    .map_err(|e| sqlstate(&e))
}

fn sqlstate(e: &sqlx::Error) -> String {
    e.as_database_error()
        .and_then(sqlx::error::DatabaseError::code)
        .map_or_else(|| e.to_string(), std::borrow::Cow::into_owned)
}

async fn strings(db: &Database, sql: &'static str) -> Vec<String> {
    sqlx::query_scalar(sql).fetch_all(db.pool()).await.unwrap()
}

/// The definitions of the primary and unique keys of `table`, sorted.
async fn keys(db: &Database, table: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT pg_get_constraintdef(oid) FROM pg_constraint
         WHERE conrelid = $1::regclass AND contype IN ('p', 'u') ORDER BY 1",
    )
    .bind(table)
    .fetch_all(db.pool())
    .await
    .unwrap()
}

async fn pending(db: &Database) -> Vec<(Uuid, i64)> {
    sqlx::query_as("SELECT tenant_id, event_seq FROM audit_pending ORDER BY event_seq")
        .fetch_all(db.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_rekey_applies_over_phase_7_data_and_a_second_run_applies_nothing() {
    let Some(db) = empty_db().await else {
        eprintln!("RUSTDRIVE_TEST_DATABASE_URL unset: skipped");
        return;
    };
    migrator_before(1100).run(db.pool()).await.unwrap();
    let (a, b) = (seed_tenant(&db).await, seed_tenant(&db).await);
    let chained = insert_event(&db, a, None, true).await.unwrap();
    insert_entry(&db, a, 1, chained).await.unwrap();
    // Chained events leave the queue in the writer's transaction; this one did.
    sqlx::query("DELETE FROM audit_pending WHERE event_seq = $1")
        .bind(chained)
        .execute(db.pool())
        .await
        .unwrap();
    let waiting = insert_event(&db, b, None, true).await.unwrap();
    insert_event(&db, b, None, false).await.unwrap();

    assert_eq!(rekey_of(db.migrate().await.unwrap()), REKEY);
    assert_eq!(db.migrate().await.unwrap(), [] as [i64; 0], "a second run");
    assert!(db.status().await.unwrap().is_current());

    assert_eq!(
        pending(&db).await,
        [(b, waiting)],
        "the queue row gained its tenant"
    );
    let moved_in = strings(&db, "SELECT moved_in::text FROM events").await;
    assert_eq!(moved_in, ["false"; 3], "existing events were written here");
    assert_eq!(keys(&db, "events").await, ["PRIMARY KEY (tenant_id, seq)"]);
    assert_eq!(
        keys(&db, "audit_log").await,
        [
            "PRIMARY KEY (tenant_id, seq)",
            "UNIQUE (tenant_id, event_seq)"
        ]
    );
    assert_eq!(
        keys(&db, "audit_pending").await,
        ["PRIMARY KEY (event_seq, tenant_id)"],
        "led by event_seq, the order the audit writer reads the queue in"
    );
    let invalid = strings(
        &db,
        "SELECT c.relname::text FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid
         WHERE i.indrelid = 'events'::regclass AND NOT (i.indisvalid AND i.indisready)",
    )
    .await;
    assert!(invalid.is_empty(), "{invalid:?}");
    let indexes = strings(
        &db,
        "SELECT indexname::text FROM pg_indexes WHERE tablename = 'events' ORDER BY 1",
    )
    .await;
    assert_eq!(
        indexes,
        [
            "events_audited",
            "events_by_drive",
            "events_by_seq",
            "events_by_time",
            "events_pkey"
        ]
    );
}

#[tokio::test]
async fn an_interrupted_concurrent_build_is_rebuilt_before_the_key_swap() {
    let Some(db) = empty_db().await else { return };
    migrator_before(1101).run(db.pool()).await.unwrap();
    let tenant = seed_tenant(&db).await;
    insert_event(&db, tenant, None, false).await.unwrap();
    // What a cancelled `CREATE INDEX CONCURRENTLY` leaves: the index exists but is invalid,
    // so 1101's `IF NOT EXISTS` skips it.
    for sql in [
        "CREATE UNIQUE INDEX events_tenant_seq ON events (tenant_id, seq)",
        "CREATE UNIQUE INDEX audit_log_tenant_event_seq_key ON audit_log (tenant_id, event_seq)",
        "UPDATE pg_index SET indisvalid = false
         WHERE indexrelid IN ('events_tenant_seq'::regclass, 'events_by_seq'::regclass,
                              'audit_log_tenant_event_seq_key'::regclass)",
    ] {
        sqlx::query(sql).execute(db.pool()).await.unwrap();
    }

    assert_eq!(rekey_of(db.migrate().await.unwrap()), REKEY[1..]);
    let invalid = strings(
        &db,
        "SELECT c.relname::text FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid
         WHERE i.indrelid IN ('events'::regclass, 'audit_log'::regclass) AND NOT i.indisvalid",
    )
    .await;
    assert!(invalid.is_empty(), "{invalid:?}");
    assert_eq!(keys(&db, "events").await, ["PRIMARY KEY (tenant_id, seq)"]);
    assert!(
        keys(&db, "audit_log")
            .await
            .contains(&"UNIQUE (tenant_id, event_seq)".to_owned())
    );
}

/// Regression: 1102 and 1104 take ACCESS EXCLUSIVE locks. Behind a long transaction the
/// request must fail after `lock_timeout` (so later readers do not queue behind it), and a
/// retry applies the rest once the transaction ended.
#[tokio::test]
async fn a_held_events_lock_fails_the_key_swap_instead_of_queueing_and_a_retry_applies_it() {
    let Some(db) = empty_db().await else { return };
    // The concurrent builds wait for older transactions, so they run before the lock is held.
    migrator_before(1102).run(db.pool()).await.unwrap();
    let mut reader = db.pool().begin().await.unwrap();
    sqlx::query("SELECT count(*) FROM events")
        .execute(&mut *reader)
        .await
        .unwrap();

    let started = std::time::Instant::now();
    let err = db.migrate().await.unwrap_err().to_string();
    assert!(err.contains("lock timeout"), "{err}");
    assert!(started.elapsed() < std::time::Duration::from_secs(30));
    let column = strings(
        &db,
        "SELECT attname::text FROM pg_attribute
         WHERE attrelid = 'events'::regclass AND attname = 'moved_in'",
    )
    .await;
    assert!(column.is_empty(), "the failed migration applied nothing");

    reader.rollback().await.unwrap();
    // sqlx keeps its migration advisory lock on the failed run's connection, so a retry is a
    // new `rustdrive migrate` process: here, a new pool after closing the old one.
    db.pool().close().await;
    let retry = connect(&db.url);
    assert_eq!(rekey_of(retry.migrate().await.unwrap()), REKEY[2..]);
    assert!(retry.status().await.unwrap().is_current());
}

#[tokio::test]
async fn two_tenants_may_hold_the_same_seq_but_one_tenant_may_not_repeat_it() {
    let Some(db) = migrated_db().await else {
        return;
    };
    let (a, b) = (seed_tenant(&db).await, seed_tenant(&db).await);
    assert_eq!(insert_event(&db, a, Some(42), false).await, Ok(42));
    assert_eq!(insert_event(&db, b, Some(42), false).await, Ok(42));
    assert_eq!(
        insert_event(&db, a, Some(42), false).await,
        Err("23505".to_owned())
    );
}

#[tokio::test]
async fn audit_log_takes_an_event_seq_once_per_tenant() {
    let Some(db) = migrated_db().await else {
        return;
    };
    let (a, b) = (seed_tenant(&db).await, seed_tenant(&db).await);
    assert_eq!(insert_entry(&db, a, 1, 7).await, Ok(()));
    assert_eq!(insert_entry(&db, b, 1, 7).await, Ok(()));
    assert_eq!(
        insert_entry(&db, a, 2, 7).await,
        Err("23505".to_owned()),
        "the same event chained twice"
    );
    assert_eq!(insert_entry(&db, a, 2, 8).await, Ok(()));
}

#[tokio::test]
async fn imported_and_moved_in_events_are_not_queued() {
    let Some(db) = migrated_db().await else {
        return;
    };
    let tenant = seed_tenant(&db).await;

    let mut import = db.pool().begin().await.unwrap();
    sqlx::query("SELECT set_config('rustdrive.tenant_import', 'on', true)")
        .execute(&mut *import)
        .await
        .unwrap();
    sqlx::query("INSERT INTO events (tenant_id, kind, audited) VALUES ($1, 'authz.denied', true)")
        .bind(tenant)
        .execute(&mut *import)
        .await
        .unwrap();
    import.commit().await.unwrap();
    sqlx::query(
        "INSERT INTO events (tenant_id, kind, audited, moved_in)
         VALUES ($1, 'authz.denied', true, true)",
    )
    .bind(tenant)
    .execute(db.pool())
    .await
    .unwrap();
    assert!(pending(&db).await.is_empty(), "nothing imported is queued");
    // Regression: the import's insert did not project `moved_in`; the trigger marked it, so
    // the dispatcher and the followers do not treat the copied event as new.
    let moved_in = strings(&db, "SELECT moved_in::text FROM events").await;
    assert_eq!(moved_in, ["true"; 2], "every imported event is moved_in");

    // The setting was transaction-local: the next audited event is queued as before.
    let local = insert_event(&db, tenant, None, true).await.unwrap();
    assert_eq!(pending(&db).await, [(tenant, local)]);
    let local_moved_in: bool = sqlx::query_scalar("SELECT moved_in FROM events WHERE seq = $1")
        .bind(local)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert!(!local_moved_in);
}
