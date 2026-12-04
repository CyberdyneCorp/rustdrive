//! `UploadRepo` and `VersionWriter` on Postgres. Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role
//! allowed to create databases); skipped otherwise. Each test runs in its own fresh database.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::{ErrorCode, UnitOfWork};
use rustdrive_domain::{
    Blob, BlobId, BlobState, Cipher, KekVersion, NodeId, NodeName, SubjectId, TenantId, Timestamp,
    Upload, UploadId, UploadPart, UploadState, UploadTarget, Version, VersionId,
};
use rustdrive_postgres::{Database, DbSettings, PgUnitOfWork};
use sqlx::Connection;
use time::macros::datetime;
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
        "rd_test_uploads_{}_{}_{}",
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

/// A tenant row with an active KEK version 1, inserted directly (other streams own the
/// tenant repository).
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
         VALUES ($1, 1, '\\x01', 'k', 'active')",
    )
    .bind(id)
    .execute(db.pool())
    .await
    .unwrap();
    TenantId::from_uuid(id)
}

/// A drive whose root folder holds one file; returns the file. Inserted directly (the tree
/// repository belongs to another stream).
async fn seed_file(db: &Database, tenant: TenantId) -> NodeId {
    let (drive, root, file) = (
        Uuid::from_u128(0xD),
        Uuid::from_u128(0xF0),
        Uuid::from_u128(0xF1),
    );
    let mut tx = db.pool().begin().await.unwrap();
    sqlx::query(
        "INSERT INTO drives (tenant_id, id, kind, name, root_id, created_by)
         VALUES ($1, $2, 'shared', 'Team', $3, 'alice')",
    )
    .bind(tenant.as_uuid())
    .bind(drive)
    .bind(root)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO nodes (tenant_id, id, drive_id, parent_id, kind, name, path, depth, created_by)
         VALUES ($1, $3, $2, NULL, 'folder', 'Team', text2ltree($5), 0, 'alice'),
                ($1, $4, $2, $3, 'file', 'a.txt', text2ltree($5 || '.' || $6), 1, 'alice')",
    )
    .bind(tenant.as_uuid())
    .bind(drive)
    .bind(root)
    .bind(file)
    .bind(root.simple().to_string())
    .bind(file.simple().to_string())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    NodeId::from_uuid(file)
}

const AT: Timestamp = datetime!(2026-12-04 12:00 UTC);

fn upload(tenant: TenantId, n: u128, expires_at: Timestamp) -> Upload {
    Upload {
        id: UploadId::from_uuid(Uuid::from_u128(n)),
        tenant,
        created_by: SubjectId::new("alice"),
        target: UploadTarget::NewFile {
            parent: NodeId::from_uuid(Uuid::from_u128(0xF0)),
            name: NodeName::parse("big.iso".to_owned()).unwrap(),
        },
        mime_type: "application/octet-stream".into(),
        length: 20 << 30,
        offset: 0,
        staging_key: format!("staging/t/{n:x}"),
        multipart_id: None,
        parts: Vec::new(),
        wrapped_dek: vec![7; 74],
        kek_version: KekVersion(1),
        cipher: Cipher::Aes256Gcm,
        sealed_state: Vec::new(),
        state: UploadState::Active,
        created_at: AT,
        updated_at: AT,
        expires_at,
    }
}

#[tokio::test]
async fn an_upload_round_trips_through_every_change_it_goes_through() {
    let Some(db) = fresh_db().await else { return };
    let (a, b) = (seed_tenant(&db, 0xA).await, seed_tenant(&db, 0xB).await);
    let uow = PgUnitOfWork::new(&db);
    let mut tx = uow.begin().await.unwrap();
    let mut up = upload(a, 1, datetime!(2026-12-05 12:00 UTC));
    tx.uploads().insert(&up).await.unwrap();
    assert_eq!(tx.uploads().get(a, up.id).await.unwrap(), Some(up.clone()));
    assert_eq!(
        tx.uploads().get(b, up.id).await.unwrap(),
        None,
        "tenant scoped"
    );

    up.offset = 10 << 20;
    up.multipart_id = Some("mp-1".into());
    up.parts = vec![
        UploadPart {
            number: 1,
            etag: "\"e1\"".into(),
        },
        UploadPart {
            number: 2,
            etag: "\"e2\"".into(),
        },
    ];
    up.sealed_state = vec![1, 2, 3];
    up.state = UploadState::Committing;
    up.updated_at = datetime!(2026-12-04 12:05 UTC);
    tx.uploads().update(&up).await.unwrap();
    assert_eq!(
        tx.uploads().get_for_update(a, up.id).await.unwrap(),
        Some(up.clone())
    );

    // A completed upload names the file it became.
    up.target = UploadTarget::NewVersion {
        file: NodeId::from_uuid(Uuid::from_u128(0xF1)),
    };
    up.state = UploadState::Completed;
    tx.uploads().update(&up).await.unwrap();
    assert_eq!(tx.uploads().get(a, up.id).await.unwrap(), Some(up.clone()));

    tx.uploads().delete(a, up.id).await.unwrap();
    assert_eq!(tx.uploads().get(a, up.id).await.unwrap(), None);
    let err = tx.uploads().update(&up).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn expired_lists_uploads_in_any_state_oldest_first() {
    let Some(db) = fresh_db().await else { return };
    let a = seed_tenant(&db, 0xA).await;
    let mut tx = PgUnitOfWork::new(&db).begin().await.unwrap();
    let states = [
        (1, datetime!(2026-12-03 10:00 UTC), UploadState::Completed),
        (2, datetime!(2026-12-03 09:00 UTC), UploadState::Active),
        (3, datetime!(2026-12-03 11:00 UTC), UploadState::Committing),
        (4, datetime!(2026-12-05 00:00 UTC), UploadState::Active),
    ];
    for (n, expires_at, state) in states {
        let up = Upload {
            state,
            ..upload(a, n, expires_at)
        };
        tx.uploads().insert(&up).await.unwrap();
    }
    let ids = |ups: Vec<Upload>| {
        ups.iter()
            .map(|u| u.id.as_uuid().as_u128())
            .collect::<Vec<_>>()
    };
    let now = datetime!(2026-12-04 00:00 UTC);
    assert_eq!(ids(tx.uploads().expired(now, 10).await.unwrap()), [2, 1, 3]);
    assert_eq!(ids(tx.uploads().expired(now, 2).await.unwrap()), [2, 1]);
}

#[tokio::test]
async fn a_second_node_waits_for_the_upload_lock_and_sees_the_new_offset() {
    let Some(db) = fresh_db().await else { return };
    let a = seed_tenant(&db, 0xA).await;
    let uow = PgUnitOfWork::new(&db);
    let mut up = upload(a, 1, datetime!(2026-12-05 12:00 UTC));
    let mut tx = uow.begin().await.unwrap();
    tx.uploads().insert(&up).await.unwrap();
    tx.commit().await.unwrap();

    let mut first = uow.begin().await.unwrap();
    first.uploads().get_for_update(a, up.id).await.unwrap();
    let second = tokio::spawn({
        let uow = uow.clone();
        async move {
            let mut tx = uow.begin().await.unwrap();
            tx.uploads()
                .get_for_update(a, up.id)
                .await
                .unwrap()
                .unwrap()
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(
        !second.is_finished(),
        "the second chunk waits for the first"
    );
    up.offset = 5 << 20;
    first.uploads().update(&up).await.unwrap();
    first.commit().await.unwrap();
    assert_eq!(second.await.unwrap().offset, 5 << 20);
}

#[tokio::test]
async fn one_lease_holder_at_a_time_and_only_it_saves() {
    let Some(db) = fresh_db().await else { return };
    let (a, b) = (seed_tenant(&db, 0xA).await, seed_tenant(&db, 0xB).await);
    let uow = PgUnitOfWork::new(&db);
    let mut up = upload(a, 1, datetime!(2026-12-05 12:00 UTC));
    let (first, second) = (Uuid::from_u128(1), Uuid::from_u128(2));
    let (now, until) = (AT, datetime!(2026-12-04 12:01 UTC));
    let later = datetime!(2026-12-04 12:02 UTC);
    let mut tx = uow.begin().await.unwrap();
    let uploads = tx.uploads();
    uploads.insert(&up).await.unwrap();

    assert!(
        !uploads
            .take_lease(b, up.id, first, (now, until))
            .await
            .unwrap(),
        "tenant scoped"
    );
    assert!(
        uploads
            .take_lease(a, up.id, first, (now, until))
            .await
            .unwrap()
    );
    assert!(
        !uploads
            .take_lease(a, up.id, second, (now, until))
            .await
            .unwrap()
    );
    assert!(uploads.renew_lease(a, up.id, first, until).await.unwrap());
    assert!(!uploads.renew_lease(a, up.id, second, until).await.unwrap());

    // The holder saves at the offset it started from, which releases the lease.
    let mut next = up.clone();
    next.offset = 5 << 20;
    assert!(!uploads.update_leased(&next, 0, second).await.unwrap());
    assert!(!uploads.update_leased(&next, 7, first).await.unwrap());
    assert_eq!(uploads.get(a, up.id).await.unwrap(), Some(up.clone()));
    assert!(uploads.update_leased(&next, 0, first).await.unwrap());
    assert_eq!(uploads.get(a, up.id).await.unwrap(), Some(next.clone()));
    assert!(
        !uploads.renew_lease(a, up.id, first, until).await.unwrap(),
        "released"
    );

    // A lapsed lease goes to the next taker; the old holder can neither renew nor save.
    assert!(
        uploads
            .take_lease(a, up.id, first, (now, until))
            .await
            .unwrap()
    );
    assert!(
        uploads
            .take_lease(a, up.id, second, (later, later))
            .await
            .unwrap()
    );
    assert!(!uploads.renew_lease(a, up.id, first, later).await.unwrap());
    up = next.clone();
    next.offset = 10 << 20;
    assert!(
        !uploads
            .update_leased(&next, up.offset, first)
            .await
            .unwrap()
    );
    uploads.release_lease(a, up.id, first).await.unwrap();
    assert!(
        !uploads
            .take_lease(a, up.id, first, (now, until))
            .await
            .unwrap(),
        "still held"
    );
    uploads.release_lease(a, up.id, second).await.unwrap();
    assert!(
        uploads
            .take_lease(a, up.id, first, (now, until))
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
}

fn version(tenant: TenantId, file: NodeId, n: u128, number: u32) -> Version {
    Version {
        id: VersionId::from_uuid(Uuid::from_u128(n)),
        tenant,
        node: file,
        number,
        blob: BlobId::from_uuid(Uuid::from_u128(0xB1)),
        size: 5_000_000_000,
        mime_type: "text/plain".into(),
        label: None,
        keep_forever: false,
        created_by: SubjectId::new("alice"),
        created_at: AT,
    }
}

fn seed_blob(tenant: TenantId) -> Blob {
    Blob {
        id: BlobId::from_uuid(Uuid::from_u128(0xB1)),
        tenant,
        confidential: false,
        locator: None,
        object_key: "t/x/b1".into(),
        size: 5_000_000_000,
        refcount: 0,
        wrapped_dek: Some(vec![1; 74]),
        kek_version: KekVersion(1),
        cipher: Cipher::Aes256Gcm,
        segment_size: 1 << 20,
        state: BlobState::Active,
        created_at: AT,
    }
}

#[tokio::test]
async fn versions_are_numbered_per_file_and_only_label_and_keep_forever_change() {
    let Some(db) = fresh_db().await else { return };
    let a = seed_tenant(&db, 0xA).await;
    let file = seed_file(&db, a).await;
    let uow = PgUnitOfWork::new(&db);
    let mut tx = uow.begin().await.unwrap();
    tx.blobs().insert_or_get(&seed_blob(a)).await.unwrap();

    assert_eq!(tx.versions().next_number(a, file).await.unwrap(), 1);
    let mut v1 = version(a, file, 1, 1);
    tx.versions().insert(&v1).await.unwrap();
    let v2 = version(a, file, 2, 2);
    tx.versions().insert(&v2).await.unwrap();
    assert_eq!(tx.versions().next_number(a, file).await.unwrap(), 3);

    v1.label = Some("final".into());
    v1.keep_forever = true;
    tx.versions().update(&v1).await.unwrap();
    tx.versions().delete(a, v2.id).await.unwrap();
    for err in [
        tx.versions().delete(a, v2.id).await.unwrap_err(),
        tx.versions().update(&v2).await.unwrap_err(),
    ] {
        assert_eq!(err.code(), ErrorCode::NotFound);
    }
    tx.commit().await.unwrap();

    let stored: Vec<(i32, Option<String>, bool, i64)> =
        sqlx::query_as("SELECT number, label, keep_forever, size FROM versions ORDER BY number")
            .fetch_all(db.pool())
            .await
            .unwrap();
    assert_eq!(stored, [(1, Some("final".to_owned()), true, 5_000_000_000)]);

    let mut tx = uow.begin().await.unwrap();
    let err = tx
        .versions()
        .insert(&version(a, file, 3, 1))
        .await
        .unwrap_err();
    assert_eq!(
        err.code(),
        ErrorCode::Conflict,
        "numbers are unique per file"
    );
}
