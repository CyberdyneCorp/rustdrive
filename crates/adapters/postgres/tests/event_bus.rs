//! The `LISTEN/NOTIFY` event bus (decision B4, task 2.5): wake-ups across nodes, the
//! post-commit publish, the resync after a reconnect, and the invalidation query.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database; two `Database` pools on it stand for two nodes.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use rustdrive_application::ports::{EventBus, Wake, Wakeups};
use rustdrive_application::{Tx, UnitOfWork};
use rustdrive_domain::{EventKind, EventSeq, NewEvent, TenantId};
use rustdrive_postgres::{Database, DbSettings, PgEventBus, PgUnitOfWork};
use sqlx::Connection;
use uuid::Uuid;

const WAIT: Duration = Duration::from_secs(5);

/// A migrated database of its own, dropped with the guard.
struct TestDb {
    db: Database,
    url: String,
    admin_url: String,
    name: String,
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
    let Ok(admin_url) = std::env::var("RUSTDRIVE_TEST_DATABASE_URL") else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL unset");
        return None;
    };
    let name = format!(
        "rd_test_bus_{}_{}_{}",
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
    db.migrate().await.unwrap();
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

async fn seed_tenant(db: &Database, n: u8) -> TenantId {
    let id = Uuid::from_u128(u128::from(n));
    sqlx::query(
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                              locator_secret_wrapped, object_secret_wrapped)
         VALUES ($1, $2, 'Org', $3, 'k', '\\x00', '\\x00', '\\x00')",
    )
    .bind(id)
    .bind(format!("org-{n}"))
    .bind(format!("org{n}"))
    .execute(db.pool())
    .await
    .unwrap();
    TenantId::from_uuid(id)
}

async fn next(wakeups: &mut Wakeups) -> Wake {
    tokio::time::timeout(WAIT, wakeups.next())
        .await
        .expect("woken in time")
        .expect("bus open")
}

async fn append(uow: &PgUnitOfWork, tenant: TenantId, kind: EventKind) -> (Box<dyn Tx>, EventSeq) {
    let mut tx = uow.begin().await.unwrap();
    let seq = tx
        .events()
        .append(&NewEvent::new(tenant, kind, None))
        .await
        .unwrap();
    (tx, seq)
}

#[tokio::test]
async fn a_publish_wakes_subscribers_on_every_node() {
    let Some(test) = fresh_db().await else {
        return;
    };
    let here = PgEventBus::new(&test.db);
    let there = PgEventBus::new(&connect(&test.url));
    let mut a = here.subscribe().await.unwrap();
    let mut b = there.subscribe().await.unwrap();
    let mut a2 = here.subscribe().await.unwrap();

    here.publish(EventSeq(42)).await.unwrap();
    assert_eq!(next(&mut a).await, Wake::Committed(EventSeq(42)));
    assert_eq!(next(&mut a2).await, Wake::Committed(EventSeq(42)));
    assert_eq!(next(&mut b).await, Wake::Committed(EventSeq(42)));
}

#[tokio::test]
async fn a_commit_publishes_its_highest_seq_and_a_rollback_nothing() {
    let Some(test) = fresh_db().await else {
        return;
    };
    let db = &test.db;
    let tenant = seed_tenant(db, 1).await;
    let uow = PgUnitOfWork::new(db).with_bus(Arc::new(PgEventBus::new(db)));
    let other_node = PgEventBus::new(&connect(&test.url));
    let mut wakeups = other_node.subscribe().await.unwrap();

    let (doomed, _) = append(&uow, tenant, EventKind::PermissionAdded).await;
    doomed.rollback().await.unwrap();
    let (mut tx, _) = append(&uow, tenant, EventKind::PermissionAdded).await;
    let last = tx
        .events()
        .append(&NewEvent::new(tenant, EventKind::FileMoved, None))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(
        next(&mut wakeups).await,
        Wake::Committed(last),
        "one wake-up, the last seq"
    );
    let quiet = tokio::time::timeout(Duration::from_millis(300), wakeups.next()).await;
    assert!(quiet.is_err(), "nothing for the rollback: {quiet:?}");
}

/// Task 1.1 of phase 5: a commit on one node's connection wakes a listener on another node
/// within a second, and one listener connection serves every subscriber of a process.
#[tokio::test]
async fn a_commit_wakes_another_node_within_a_second_over_one_listener() {
    let Some(test) = fresh_db().await else {
        return;
    };
    let db = &test.db;
    let tenant = seed_tenant(db, 1).await;
    let uow = PgUnitOfWork::new(db).with_bus(Arc::new(PgEventBus::new(db)));
    let node = PgEventBus::new(&connect(&test.url));
    let mut subscribers = Vec::new();
    for _ in 0..3 {
        subscribers.push(node.subscribe().await.unwrap());
    }

    let mut admin = sqlx::PgConnection::connect(&test.url).await.unwrap();
    let listeners: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity
         WHERE datname = current_database() AND pid <> pg_backend_pid()
           AND query LIKE '%LISTEN%rustdrive_events%'",
    )
    .fetch_one(&mut admin)
    .await
    .unwrap();
    assert_eq!(listeners, 1, "three subscribers, one listener connection");

    let (tx, seq) = append(&uow, tenant, EventKind::FileRenamed).await;
    let committed = std::time::Instant::now();
    tx.commit().await.unwrap();
    for wakeups in &mut subscribers {
        let wake = tokio::time::timeout(Duration::from_secs(1), wakeups.next()).await;
        assert_eq!(wake.expect("woken within 1 s"), Some(Wake::Committed(seq)));
    }
    assert!(committed.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn a_dropped_listener_reconnects_and_asks_for_a_resync() {
    let Some(test) = fresh_db().await else {
        return;
    };
    let bus = PgEventBus::new(&test.db);
    let mut wakeups = bus.subscribe().await.unwrap();
    let mut admin = sqlx::PgConnection::connect(&test.url).await.unwrap();
    let killed: Vec<bool> = sqlx::query_scalar(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
         WHERE datname = current_database() AND pid <> pg_backend_pid()
           AND query LIKE '%LISTEN%rustdrive_events%'",
    )
    .fetch_all(&mut admin)
    .await
    .unwrap();
    assert_eq!(killed, [true], "one listener connection");

    // Notifications sent while it was away are lost; the resync stands for them.
    assert_eq!(next(&mut wakeups).await, Wake::Resync);
    bus.publish(EventSeq(7)).await.unwrap();
    assert_eq!(
        next(&mut wakeups).await,
        Wake::Committed(EventSeq(7)),
        "listening again"
    );
}

#[tokio::test]
async fn the_invalidation_query_names_each_tenant_with_kinds_in_the_range() {
    let Some(test) = fresh_db().await else {
        return;
    };
    let db = &test.db;
    let (one, two) = (seed_tenant(db, 1).await, seed_tenant(db, 2).await);
    let uow = PgUnitOfWork::new(db);
    let mut last = EventSeq(0);
    let mut seqs = Vec::new();
    for (tenant, kind) in [
        (one, EventKind::FileRenamed),
        (one, EventKind::PermissionRemoved),
        (two, EventKind::FileMoved),
        (one, EventKind::FileMoved),
    ] {
        let (tx, seq) = append(&uow, tenant, kind).await;
        tx.commit().await.unwrap();
        seqs.push(seq);
        last = seq;
    }
    let [renamed, revoked, moved_two, _] = seqs[..] else {
        unreachable!()
    };

    let mut tx = uow.begin().await.unwrap();
    let reader = tx.event_reader();
    let kinds = [EventKind::PermissionRemoved, EventKind::FileMoved];
    let mut every = reader
        .tenants_with_kinds(EventSeq(0), last, &kinds)
        .await
        .unwrap();
    every.sort_unstable();
    assert_eq!(every, [one, two], "each tenant once");
    let found = reader.tenants_with_kinds(renamed, revoked, &kinds).await;
    assert_eq!(found.unwrap(), [one]);
    let found = reader.tenants_with_kinds(revoked, moved_two, &kinds).await;
    assert_eq!(found.unwrap(), [two], "the other tenant");
    let found = reader
        .tenants_with_kinds(EventSeq(0), renamed, &kinds)
        .await;
    assert_eq!(found.unwrap(), [], "a kind outside the list");
    let found = reader
        .tenants_with_kinds(last, EventSeq(i64::MAX), &kinds)
        .await;
    assert_eq!(found.unwrap(), [], "nothing after the range");
}

/// The decision cache's invalidator bounds its wait for open writers (task 2.5).
#[tokio::test]
async fn the_watermark_wait_can_be_bounded() {
    let Some(test) = fresh_db().await else {
        return;
    };
    let db = &test.db;
    let tenant = seed_tenant(db, 1).await;
    let uow = PgUnitOfWork::new(db);
    let (open, _) = append(&uow, tenant, EventKind::FileRenamed).await;

    let mut tx = uow.begin().await.unwrap();
    let started = std::time::Instant::now();
    let err = tx
        .event_reader()
        .safe_watermark_within(Duration::from_millis(100))
        .await
        .unwrap_err();
    let waited = started.elapsed();
    assert_eq!(err.code(), rustdrive_application::ErrorCode::Unavailable);
    assert!(waited < Duration::from_secs(1), "waited {waited:?}");
    open.rollback().await.unwrap();
}
