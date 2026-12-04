//! `IdempotencyStore` on Postgres. Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create
//! databases); skipped otherwise. Each test runs in its own fresh database.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::time::Duration;

use rustdrive_application::ports::idempotency_store::{
    IdempotencyKey, MAX_STORED_BODY, StoredResponse,
};
use rustdrive_application::{ErrorCode, UnitOfWork};
use rustdrive_domain::{SubjectId, TenantId, Timestamp};
use rustdrive_postgres::{Database, DbSettings, PgUnitOfWork};
use sqlx::Connection;
use uuid::Uuid;

const DAY: Duration = Duration::from_hours(24);

fn now() -> Timestamp {
    Timestamp::from_unix_timestamp(1_796_000_000).unwrap()
}

fn key(tenant: TenantId, actor: &str, key: &str) -> IdempotencyKey {
    IdempotencyKey {
        tenant,
        actor: SubjectId::new(actor),
        key: key.to_owned(),
    }
}

fn response(body: &[u8], at: Timestamp) -> StoredResponse {
    StoredResponse {
        request_hash: vec![1, 2, 3],
        status: 201,
        content_type: "application/json".into(),
        body: body.to_vec(),
        created_at: at,
        expires_at: at + DAY,
    }
}

#[tokio::test]
async fn stored_responses_round_trip_until_they_expire() {
    let Some((uow, tenant)) = setup().await else {
        return;
    };
    let k = key(tenant, "alice", "k1");
    let stored = response(br#"{"id":1}"#, now());
    let mut tx = uow.begin().await.unwrap();
    tx.idempotency().put(&k, &stored).await.unwrap();
    tx.commit().await.unwrap();

    let mut tx = uow.begin().await.unwrap();
    let store = tx.idempotency();
    assert_eq!(store.get(&k, now()).await.unwrap(), Some(stored));
    assert_eq!(store.get(&k, now() + DAY).await.unwrap(), None);
    let other_actor = key(tenant, "bob", "k1");
    assert_eq!(store.get(&other_actor, now()).await.unwrap(), None);
}

#[tokio::test]
async fn a_live_key_is_a_conflict_and_an_expired_one_is_replaced() {
    let Some((uow, tenant)) = setup().await else {
        return;
    };
    let k = key(tenant, "alice", "k1");
    let mut tx = uow.begin().await.unwrap();
    let store = tx.idempotency();
    store.put(&k, &response(b"{}", now())).await.unwrap();
    let err = store
        .put(&k, &response(b"{\"x\":1}", now()))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);

    let later = now() + DAY;
    let replacement = response(b"{\"x\":2}", later);
    store.put(&k, &replacement).await.unwrap();
    assert_eq!(store.get(&k, later).await.unwrap(), Some(replacement));
}

#[tokio::test]
async fn oversized_bodies_are_refused() {
    let Some((uow, tenant)) = setup().await else {
        return;
    };
    let mut tx = uow.begin().await.unwrap();
    let big = vec![b'x'; MAX_STORED_BODY + 1];
    let err = tx
        .idempotency()
        .put(&key(tenant, "alice", "k"), &response(&big, now()))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::PayloadTooLarge);
    let exact = vec![b'x'; MAX_STORED_BODY];
    tx.idempotency()
        .put(&key(tenant, "alice", "k"), &response(&exact, now()))
        .await
        .unwrap();
}

#[tokio::test]
async fn purge_deletes_only_expired_keys_up_to_the_limit() {
    let Some((uow, tenant)) = setup().await else {
        return;
    };
    let mut tx = uow.begin().await.unwrap();
    let store = tx.idempotency();
    for i in 0..3 {
        let at = now() - DAY - Duration::from_secs(i);
        store
            .put(
                &key(tenant, "alice", &format!("old{i}")),
                &response(b"{}", at),
            )
            .await
            .unwrap();
    }
    let live = key(tenant, "alice", "live");
    store.put(&live, &response(b"{}", now())).await.unwrap();

    assert_eq!(store.purge_expired(now(), 2).await.unwrap(), 2);
    assert_eq!(store.purge_expired(now(), 10).await.unwrap(), 1);
    assert_eq!(store.purge_expired(now(), 10).await.unwrap(), 0);
    assert!(store.get(&live, now()).await.unwrap().is_some());
}

/// A migrated fresh database with one tenant.
async fn setup() -> Option<(PgUnitOfWork, TenantId)> {
    let db = fresh_db().await?;
    db.migrate().await.unwrap();
    let id = Uuid::from_u128(0xA);
    sqlx::query(
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                              locator_secret_wrapped, object_secret_wrapped)
         VALUES ($1, 'org-a', 'Org', 'a', 'k', '\\x00', '\\x00', '\\x00')",
    )
    .bind(id)
    .execute(db.pool())
    .await
    .unwrap();
    Some((PgUnitOfWork::new(&db), TenantId::from_uuid(id)))
}

async fn fresh_db() -> Option<Database> {
    // The clock alone collides when tests start in the same microsecond (macOS clock
    // resolution); the process id and a counter make the name unique.
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
    let name = format!(
        "rd_test_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    );
    let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
    // `name` is `rd_test_` plus digits and underscores, so interpolating it is safe.
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut admin)
        .await
        .unwrap();
    let (base, _) = admin_url.rsplit_once('/').unwrap();
    let db = Database::connect_lazy(&DbSettings {
        url: format!("{base}/{name}"),
        max_connections: 2,
    })
    .unwrap();
    Some(db)
}
