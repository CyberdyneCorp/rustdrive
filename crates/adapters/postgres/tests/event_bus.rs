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

/// A migrated database and its URL.
async fn fresh_db() -> Option<(Database, String)> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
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
    Some((db, url))
}

fn connect(url: &str) -> Database {
    Database::connect_lazy(&DbSettings {
        url: url.to_owned(),
        max_connections: 4,
    })
    .unwrap()
}

async fn seed_tenant(db: &Database) -> TenantId {
    let id = Uuid::from_u128(1);
    sqlx::query(
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                              locator_secret_wrapped, object_secret_wrapped)
         VALUES ($1, 'org-1', 'Org', 'org1', 'k', '\\x00', '\\x00', '\\x00')",
    )
    .bind(id)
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
    let Some((db, url)) = fresh_db().await else {
        return;
    };
    let here = PgEventBus::new(&db);
    let there = PgEventBus::new(&connect(&url));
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
    let Some((db, url)) = fresh_db().await else {
        return;
    };
    let tenant = seed_tenant(&db).await;
    let uow = PgUnitOfWork::new(&db).with_bus(Arc::new(PgEventBus::new(&db)));
    let other_node = PgEventBus::new(&connect(&url));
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

#[tokio::test]
async fn a_dropped_listener_reconnects_and_asks_for_a_resync() {
    let Some((db, url)) = fresh_db().await else {
        return;
    };
    let bus = PgEventBus::new(&db);
    let mut wakeups = bus.subscribe().await.unwrap();
    let mut admin = sqlx::PgConnection::connect(&url).await.unwrap();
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
async fn the_invalidation_query_finds_kinds_in_any_tenant_within_the_range() {
    let Some((db, _)) = fresh_db().await else {
        return;
    };
    let tenant = seed_tenant(&db).await;
    let uow = PgUnitOfWork::new(&db);
    let (tx, renamed) = append(&uow, tenant, EventKind::FileRenamed).await;
    tx.commit().await.unwrap();
    let (tx, revoked) = append(&uow, tenant, EventKind::PermissionRemoved).await;
    tx.commit().await.unwrap();

    let mut tx = uow.begin().await.unwrap();
    let reader = tx.event_reader();
    let kinds = [EventKind::PermissionRemoved, EventKind::FileMoved];
    assert!(
        reader
            .any_of_kinds(EventSeq(0), revoked, &kinds)
            .await
            .unwrap()
    );
    assert!(reader.any_of_kinds(renamed, revoked, &kinds).await.unwrap());
    assert!(
        !reader
            .any_of_kinds(EventSeq(0), renamed, &kinds)
            .await
            .unwrap()
    );
    assert!(
        !reader
            .any_of_kinds(revoked, EventSeq(i64::MAX), &kinds)
            .await
            .unwrap()
    );
}
