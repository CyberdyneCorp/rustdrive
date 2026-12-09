//! `IdempotencyStore` on Postgres. Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create
//! databases); skipped otherwise. Each test runs in its own fresh database.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::time::Duration;

use rustdrive_application::ports::IdempotencyStore;
use rustdrive_application::ports::idempotency_store::{
    Claim, ClaimRequest, IdempotencyKey, MAX_STORED_BODY, StoredResponse,
};
use rustdrive_application::{ErrorCode, UnitOfWork};
use rustdrive_domain::{SubjectId, TenantId, Timestamp};
use rustdrive_postgres::{Database, DbSettings, PgUnitOfWork};
use sqlx::Connection;
use uuid::Uuid;

const DAY: Duration = Duration::from_hours(24);
const LEASE: Duration = Duration::from_mins(5);
const HASH: [u8; 3] = [1, 2, 3];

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

fn claim_at(at: Timestamp, hash: &[u8]) -> ClaimRequest {
    ClaimRequest {
        request_hash: hash.to_vec(),
        now: at,
        lease_expires_at: at + LEASE,
    }
}

fn response(body: &[u8], at: Timestamp) -> StoredResponse {
    StoredResponse {
        request_hash: HASH.to_vec(),
        status: 201,
        content_type: "application/json".into(),
        headers: vec![
            ("etag".into(), "\"v1\"".into()),
            ("location".into(), "/v1/files/1".into()),
        ],
        body: body.to_vec(),
        created_at: at,
        expires_at: at + DAY,
    }
}

/// Claims `k` at `at` and completes it with `stored`.
async fn store(tx: &mut dyn IdempotencyStore, k: &IdempotencyKey, stored: &StoredResponse) {
    let claim = tx
        .claim(k, &claim_at(stored.created_at, &HASH))
        .await
        .unwrap();
    assert_eq!(claim, Claim::Acquired);
    tx.complete(k, stored).await.unwrap();
}

#[tokio::test]
async fn a_claim_is_in_flight_until_completed_then_done_until_it_expires() {
    let Some((_db, uow, tenant)) = setup().await else {
        return;
    };
    let k = key(tenant, "alice", "k1");
    let mut tx = uow.begin().await.unwrap();
    let store = tx.idempotency();
    assert_eq!(
        store.claim(&k, &claim_at(now(), &HASH)).await.unwrap(),
        Claim::Acquired
    );
    let again = store.claim(&k, &claim_at(now(), &[9])).await.unwrap();
    assert_eq!(
        again,
        Claim::InFlight {
            request_hash: HASH.to_vec()
        }
    );
    assert_eq!(store.get(&k, now()).await.unwrap(), None);

    let stored = response(br#"{"id":1}"#, now());
    store.complete(&k, &stored).await.unwrap();
    tx.commit().await.unwrap();

    let mut tx = uow.begin().await.unwrap();
    let store = tx.idempotency();
    let later = now() + LEASE;
    let replay = store.claim(&k, &claim_at(later, &HASH)).await.unwrap();
    assert_eq!(replay, Claim::Done(stored.clone()));
    assert_eq!(store.get(&k, now()).await.unwrap(), Some(stored));
    assert_eq!(store.get(&k, now() + DAY).await.unwrap(), None);
    let other_actor = key(tenant, "bob", "k1");
    assert_eq!(store.get(&other_actor, now()).await.unwrap(), None);
    let expired = store
        .claim(&k, &claim_at(now() + DAY, &HASH))
        .await
        .unwrap();
    assert_eq!(expired, Claim::Acquired);
}

#[tokio::test]
async fn complete_needs_the_claim_with_the_same_hash() {
    let Some((_db, uow, tenant)) = setup().await else {
        return;
    };
    let k = key(tenant, "alice", "k1");
    let mut tx = uow.begin().await.unwrap();
    let store = tx.idempotency();
    let stored = response(b"{}", now());
    let err = store.complete(&k, &stored).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);

    store.claim(&k, &claim_at(now(), &[7])).await.unwrap();
    let err = store.complete(&k, &stored).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
    assert_eq!(store.get(&k, now()).await.unwrap(), None);
}

#[tokio::test]
async fn release_frees_a_claim_but_not_a_finished_response() {
    let Some((_db, uow, tenant)) = setup().await else {
        return;
    };
    let k = key(tenant, "alice", "k1");
    let mut tx = uow.begin().await.unwrap();
    let store = tx.idempotency();
    store.claim(&k, &claim_at(now(), &HASH)).await.unwrap();
    store.release(&k, &[9]).await.unwrap();
    let held = store.claim(&k, &claim_at(now(), &HASH)).await.unwrap();
    assert!(
        matches!(held, Claim::InFlight { .. }),
        "another hash does not release"
    );
    store.release(&k, &HASH).await.unwrap();
    assert_eq!(
        store.claim(&k, &claim_at(now(), &HASH)).await.unwrap(),
        Claim::Acquired
    );

    let stored = response(b"{}", now());
    store.complete(&k, &stored).await.unwrap();
    store.release(&k, &HASH).await.unwrap();
    assert_eq!(store.get(&k, now()).await.unwrap(), Some(stored));
}

#[tokio::test]
async fn a_lapsed_claim_can_be_taken_over() {
    let Some((_db, uow, tenant)) = setup().await else {
        return;
    };
    let k = key(tenant, "alice", "k1");
    let mut tx = uow.begin().await.unwrap();
    let store = tx.idempotency();
    store.claim(&k, &claim_at(now(), &[1])).await.unwrap();
    let before = now() + LEASE - Duration::from_secs(1);
    let held = store.claim(&k, &claim_at(before, &[2])).await.unwrap();
    assert!(matches!(held, Claim::InFlight { .. }));
    let lapsed = store
        .claim(&k, &claim_at(now() + LEASE, &[2]))
        .await
        .unwrap();
    assert_eq!(lapsed, Claim::Acquired);
}

#[tokio::test]
async fn oversized_bodies_are_refused() {
    let Some((_db, uow, tenant)) = setup().await else {
        return;
    };
    let k = key(tenant, "alice", "k");
    let mut tx = uow.begin().await.unwrap();
    let store = tx.idempotency();
    store.claim(&k, &claim_at(now(), &HASH)).await.unwrap();
    let big = vec![b'x'; MAX_STORED_BODY + 1];
    let err = store
        .complete(&k, &response(&big, now()))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::PayloadTooLarge);
    let exact = vec![b'x'; MAX_STORED_BODY];
    store.complete(&k, &response(&exact, now())).await.unwrap();
}

#[tokio::test]
async fn purge_deletes_only_expired_keys_up_to_the_limit() {
    let Some((_db, uow, tenant)) = setup().await else {
        return;
    };
    let mut tx = uow.begin().await.unwrap();
    let tx_store = tx.idempotency();
    for i in 0..2 {
        let at = now() - DAY - Duration::from_secs(i);
        store(
            tx_store,
            &key(tenant, "alice", &format!("old{i}")),
            &response(b"{}", at),
        )
        .await;
    }
    let lapsed = key(tenant, "alice", "lapsed");
    tx_store
        .claim(&lapsed, &claim_at(now() - LEASE, &HASH))
        .await
        .unwrap();
    let live = key(tenant, "alice", "live");
    store(tx_store, &live, &response(b"{}", now())).await;
    let pending = key(tenant, "alice", "pending");
    tx_store
        .claim(&pending, &claim_at(now(), &HASH))
        .await
        .unwrap();

    assert_eq!(tx_store.purge_expired(now(), 2).await.unwrap(), 2);
    assert_eq!(tx_store.purge_expired(now(), 10).await.unwrap(), 1);
    assert_eq!(tx_store.purge_expired(now(), 10).await.unwrap(), 0);
    assert!(tx_store.get(&live, now()).await.unwrap().is_some());
    let still = tx_store
        .claim(&pending, &claim_at(now(), &HASH))
        .await
        .unwrap();
    assert!(matches!(still, Claim::InFlight { .. }));
}

/// A migrated fresh database with one tenant; keep the `TestDb` until the test ends.
async fn setup() -> Option<(TestDb, PgUnitOfWork, TenantId)> {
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
    let uow = PgUnitOfWork::new(&db);
    Some((db, uow, TenantId::from_uuid(id)))
}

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
    let db = TestDb {
        db,
        admin_url,
        name,
    };
    Some(db)
}
