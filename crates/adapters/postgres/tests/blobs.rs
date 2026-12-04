//! `BlobRepo` on Postgres. Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create
//! databases); skipped otherwise. Each test runs in its own fresh database.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::{ErrorCode, UnitOfWork};
use rustdrive_domain::{Blob, BlobId, BlobState, Cipher, KekVersion, Locator, TenantId};
use rustdrive_postgres::{Database, DbSettings, PgUnitOfWork};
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
        "rd_test_blobs_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    );
    let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
    // `name` is letters, digits and underscores only, so interpolating it is safe.
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut admin)
        .await
        .unwrap();
    let (base, _) = admin_url.rsplit_once('/').unwrap();
    let db = Database::connect_lazy(&DbSettings {
        url: format!("{base}/{name}"),
        max_connections: 4,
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

/// A tenant row with KEK versions 1 (retired) and 2 (active). The tenant repository belongs to
/// another stream, so the rows are inserted directly.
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
    sqlx::query(
        "INSERT INTO tenant_keks (tenant_id, version, wrapped, kms_key_id, state)
         VALUES ($1, 1, '\\x01', 'k', 'retired'), ($1, 2, '\\x02', 'k', 'active')",
    )
    .bind(id)
    .execute(db.pool())
    .await
    .unwrap();
    TenantId::from_uuid(id)
}

fn blob(tenant: TenantId, n: u128, locator: Option<&[u8]>) -> Blob {
    Blob {
        id: BlobId::from_uuid(Uuid::from_u128(n)),
        tenant,
        confidential: locator.is_none(),
        locator: locator.map(|l| Locator(l.to_vec())),
        object_key: format!("t/x/{n:x}"),
        size: 5_000_000_000,
        refcount: 0,
        wrapped_dek: Some(vec![u8::try_from(n).unwrap(); 74]),
        kek_version: KekVersion(1),
        cipher: Cipher::Aes256Gcm,
        segment_size: 1 << 20,
        state: BlobState::Active,
        created_at: time::macros::datetime!(2026-12-04 12:00 UTC),
    }
}

#[tokio::test]
async fn insert_round_trips_and_dedups_by_locator_per_tenant() {
    let Some(db) = fresh_db().await else { return };
    let (a, b) = (seed_tenant(&db, 0xA).await, seed_tenant(&db, 0xB).await);
    let uow = PgUnitOfWork::new(&db);
    let mut tx = uow.begin().await.unwrap();

    let first = blob(a, 1, Some(b"loc"));
    assert_eq!(tx.blobs().insert_or_get(&first).await.unwrap(), first);
    assert_eq!(
        tx.blobs().get(a, first.id).await.unwrap(),
        Some(first.clone())
    );

    let same_content = blob(a, 2, Some(b"loc"));
    assert_eq!(
        tx.blobs().insert_or_get(&same_content).await.unwrap(),
        first
    );
    assert_eq!(tx.blobs().get(a, same_content.id).await.unwrap(), None);

    // Another tenant never dedups against tenant A, and cannot read A's blob.
    let other = blob(b, 3, Some(b"loc"));
    assert_eq!(tx.blobs().insert_or_get(&other).await.unwrap(), other);
    assert_eq!(tx.blobs().get(b, first.id).await.unwrap(), None);
    let found = tx
        .blobs()
        .find_by_locator(b, &Locator(b"loc".to_vec()))
        .await
        .unwrap();
    assert_eq!(found.map(|f| f.id), Some(other.id));

    // Confidential blobs have no locator and are always inserted.
    for n in [4, 5] {
        let c = blob(a, n, None);
        assert_eq!(tx.blobs().insert_or_get(&c).await.unwrap(), c);
    }
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn reusing_an_object_key_is_a_conflict() {
    let Some(db) = fresh_db().await else { return };
    let a = seed_tenant(&db, 0xA).await;
    let mut tx = PgUnitOfWork::new(&db).begin().await.unwrap();
    tx.blobs().insert_or_get(&blob(a, 1, None)).await.unwrap();
    let clash = Blob {
        id: BlobId::from_uuid(Uuid::from_u128(9)),
        ..blob(a, 1, None)
    };
    let err = tx.blobs().insert_or_get(&clash).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
}

#[tokio::test]
async fn concurrent_inserts_of_one_locator_make_one_blob() {
    let Some(db) = fresh_db().await else { return };
    let a = seed_tenant(&db, 0xA).await;
    let uow = PgUnitOfWork::new(&db);

    let mut first = uow.begin().await.unwrap();
    let won = first
        .blobs()
        .insert_or_get(&blob(a, 1, Some(b"same")))
        .await
        .unwrap();
    // The second insert blocks on the first transaction's uncommitted row.
    let second = tokio::spawn({
        let uow = uow.clone();
        async move {
            let mut tx = uow.begin().await.unwrap();
            let got = tx
                .blobs()
                .insert_or_get(&blob(a, 2, Some(b"same")))
                .await
                .unwrap();
            tx.blobs().add_refs(a, got.id, 1).await.unwrap();
            tx.commit().await.unwrap();
            got
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(
        !second.is_finished(),
        "the second insert waits for the first"
    );
    first.blobs().add_refs(a, won.id, 1).await.unwrap();
    first.commit().await.unwrap();

    let lost = second.await.unwrap();
    assert_eq!(lost.id, won.id);
    let mut tx = uow.begin().await.unwrap();
    assert_eq!(
        tx.blobs().get(a, won.id).await.unwrap().unwrap().refcount,
        2
    );
}

#[tokio::test]
async fn reference_counts_are_exact_and_never_negative() {
    let Some(db) = fresh_db().await else { return };
    let a = seed_tenant(&db, 0xA).await;
    let uow = PgUnitOfWork::new(&db);
    let mut tx = uow.begin().await.unwrap();
    let id = tx
        .blobs()
        .insert_or_get(&blob(a, 1, Some(b"l")))
        .await
        .unwrap()
        .id;

    assert_eq!(tx.blobs().add_refs(a, id, 3).await.unwrap(), 3);
    assert_eq!(tx.blobs().add_refs(a, id, -2).await.unwrap(), 1);
    let err = tx.blobs().add_refs(a, id, -2).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
    // The refused update left the transaction usable and the count unchanged.
    assert_eq!(tx.blobs().add_refs(a, id, -1).await.unwrap(), 0);
    assert_eq!(tx.blobs().get(a, id).await.unwrap().unwrap().refcount, 0);

    let missing = BlobId::from_uuid(Uuid::from_u128(77));
    let err = tx.blobs().add_refs(a, missing, 1).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let b = seed_tenant(&db, 0xB).await;
    let err = tx.blobs().add_refs(b, id, 1).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound, "another tenant's blob");
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn destroy_erases_the_dek_and_survives_rotation() {
    let Some(db) = fresh_db().await else { return };
    let a = seed_tenant(&db, 0xA).await;
    let mut tx = PgUnitOfWork::new(&db).begin().await.unwrap();
    let id = tx
        .blobs()
        .insert_or_get(&blob(a, 1, Some(b"l")))
        .await
        .unwrap()
        .id;

    tx.blobs().destroy(a, id).await.unwrap();
    let gone = tx.blobs().get(a, id).await.unwrap().unwrap();
    assert_eq!((gone.state, gone.wrapped_dek), (BlobState::Destroyed, None));
    tx.blobs().destroy(a, id).await.unwrap(); // idempotent

    // A re-wrap racing the shred does not bring the DEK back.
    tx.blobs()
        .rewrap(a, id, &[9; 74], KekVersion(2))
        .await
        .unwrap();
    let still = tx.blobs().get(a, id).await.unwrap().unwrap();
    assert_eq!(
        (still.wrapped_dek, still.kek_version),
        (None, KekVersion(1))
    );

    let missing = BlobId::from_uuid(Uuid::from_u128(77));
    assert_eq!(
        tx.blobs().destroy(a, missing).await.unwrap_err().code(),
        ErrorCode::NotFound
    );
    let err = tx
        .blobs()
        .rewrap(a, missing, &[1], KekVersion(2))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn rotation_batches_walk_live_blobs_in_id_order() {
    let Some(db) = fresh_db().await else { return };
    let a = seed_tenant(&db, 0xA).await;
    let b = seed_tenant(&db, 0xB).await;
    let mut tx = PgUnitOfWork::new(&db).begin().await.unwrap();
    for n in 1..=5 {
        tx.blobs().insert_or_get(&blob(a, n, None)).await.unwrap();
    }
    tx.blobs().insert_or_get(&blob(b, 6, None)).await.unwrap();
    let current = Blob {
        kek_version: KekVersion(2),
        ..blob(a, 7, None)
    };
    tx.blobs().insert_or_get(&current).await.unwrap();
    tx.blobs()
        .destroy(a, BlobId::from_uuid(Uuid::from_u128(3)))
        .await
        .unwrap();

    let ids = |blobs: Vec<Blob>| {
        blobs
            .iter()
            .map(|b| b.id.as_uuid().as_u128())
            .collect::<Vec<_>>()
    };
    let first = tx
        .blobs()
        .needing_rewrap(a, KekVersion(2), None, 2)
        .await
        .unwrap();
    assert_eq!(ids(first.clone()), [1, 2]);
    for blob in &first {
        tx.blobs()
            .rewrap(a, blob.id, &[0xCC; 74], KekVersion(2))
            .await
            .unwrap();
    }
    let after = Some(first[1].id);
    let rest = tx
        .blobs()
        .needing_rewrap(a, KekVersion(2), after, 10)
        .await
        .unwrap();
    assert_eq!(
        ids(rest),
        [4, 5],
        "destroyed, current-version and other tenants' blobs skipped"
    );

    let moved = tx.blobs().get(a, first[0].id).await.unwrap().unwrap();
    assert_eq!(
        (moved.kek_version, moved.wrapped_dek),
        (KekVersion(2), Some(vec![0xCC; 74]))
    );
    let left = tx
        .blobs()
        .needing_rewrap(a, KekVersion(2), None, 10)
        .await
        .unwrap();
    assert_eq!(ids(left), [4, 5]);
}

/// Regression: a shredded blob kept its locator, so re-uploading the same content deduped onto
/// it and every download of the new upload failed with `content_destroyed`.
#[tokio::test]
async fn content_uploaded_again_after_a_shred_is_a_new_blob() {
    let Some(db) = fresh_db().await else { return };
    let a = seed_tenant(&db, 0xA).await;
    let mut tx = PgUnitOfWork::new(&db).begin().await.unwrap();
    let shredded = tx
        .blobs()
        .insert_or_get(&blob(a, 1, Some(b"same")))
        .await
        .unwrap();
    tx.blobs().destroy(a, shredded.id).await.unwrap();
    let gone = tx.blobs().get(a, shredded.id).await.unwrap().unwrap();
    assert_eq!(gone.locator, None, "a shred frees the locator");
    let locator = Locator(b"same".to_vec());
    assert_eq!(tx.blobs().find_by_locator(a, &locator).await.unwrap(), None);

    // Same content: same locator and same (convergent) object key.
    let again = Blob {
        object_key: shredded.object_key.clone(),
        ..blob(a, 2, Some(b"same"))
    };
    let stored = tx.blobs().insert_or_get(&again).await.unwrap();
    assert_eq!(stored, again);
    assert_eq!(stored.state, BlobState::Active);
    let found = tx.blobs().find_by_locator(a, &locator).await.unwrap();
    assert_eq!(found.map(|b| b.id), Some(again.id));
    tx.commit().await.unwrap();
}

/// Regression: a live blob under a shredded KEK must not take part in dedup either.
#[tokio::test]
async fn blobs_under_a_destroyed_kek_never_dedup() {
    let Some(db) = fresh_db().await else { return };
    let a = seed_tenant(&db, 0xA).await;
    let mut tx = PgUnitOfWork::new(&db).begin().await.unwrap();
    let old = tx
        .blobs()
        .insert_or_get(&blob(a, 1, Some(b"same")))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    sqlx::query(
        "UPDATE tenant_keks SET wrapped = NULL, state = 'destroyed'
         WHERE tenant_id = $1 AND version = 1",
    )
    .bind(a.as_uuid())
    .execute(db.pool())
    .await
    .unwrap();

    let mut tx = PgUnitOfWork::new(&db).begin().await.unwrap();
    let locator = Locator(b"same".to_vec());
    assert_eq!(tx.blobs().find_by_locator(a, &locator).await.unwrap(), None);
    let fresh = Blob {
        kek_version: KekVersion(2),
        object_key: old.object_key.clone(),
        ..blob(a, 2, Some(b"same"))
    };
    assert_eq!(tx.blobs().insert_or_get(&fresh).await.unwrap(), fresh);
    let retired = tx.blobs().get(a, old.id).await.unwrap().unwrap();
    assert_eq!(
        (retired.state, retired.locator, retired.wrapped_dek),
        (BlobState::Destroyed, None, None)
    );
    tx.commit().await.unwrap();
}
