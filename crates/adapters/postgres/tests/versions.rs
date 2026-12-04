//! `VersionHistory` on Postgres. Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create
//! databases); skipped otherwise. Each test runs in its own fresh database.
//!
//! Blobs are seeded through `BlobRepo`. The tree and version writers belong to other streams,
//! so tenants, drives, nodes and version rows are inserted directly.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::UnitOfWork;
use rustdrive_application::ports::page::{PageCursor, PageRequest};
use rustdrive_domain::{
    Blob, BlobId, BlobState, Cipher, KekVersion, NodeId, SubjectId, TenantId, Version, VersionId,
};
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
        "rd_test_versions_{}_{}_{}",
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

fn at() -> time::OffsetDateTime {
    time::macros::datetime!(2026-12-04 12:00 UTC)
}

/// A tenant with an active KEK, a personal drive and its root folder `0x10`.
async fn seed_tenant(db: &Database, n: u128) -> TenantId {
    let id = Uuid::from_u128(n);
    let root = Uuid::from_u128(n << 8 | 0x10);
    let drive = Uuid::from_u128(n << 8 | 0x0D);
    let statements = [
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                              locator_secret_wrapped, object_secret_wrapped)
         VALUES ($1, 'org-' || $1::text, 'Org', $1::text, 'k', '\\x00', '\\x00', '\\x00')",
        "INSERT INTO tenant_keks (tenant_id, version, wrapped, kms_key_id, state)
         VALUES ($1, 1, '\\x01', 'k', 'active')",
    ];
    for sql in statements {
        sqlx::query(sql).bind(id).execute(db.pool()).await.unwrap();
    }
    let mut tx = db.pool().begin().await.unwrap();
    sqlx::query(
        "INSERT INTO drives (tenant_id, id, kind, owner_id, name, root_id, created_by)
         VALUES ($1, $2, 'personal', 'alice', 'My Drive', $3, 'alice')",
    )
    .bind(id)
    .bind(drive)
    .bind(root)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO nodes (tenant_id, id, drive_id, kind, name, path, depth, created_by)
         VALUES ($1, $2, $3, 'folder', 'My Drive', text2ltree(replace($2::text, '-', '')), 0,
                 'alice')",
    )
    .bind(id)
    .bind(root)
    .bind(drive)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    TenantId::from_uuid(id)
}

/// A file under the tenant's root.
async fn seed_file(db: &Database, tenant: TenantId, n: u128) -> NodeId {
    let t = tenant.as_uuid().as_u128();
    let (root, drive) = (
        Uuid::from_u128(t << 8 | 0x10),
        Uuid::from_u128(t << 8 | 0x0D),
    );
    let id = Uuid::from_u128(n);
    sqlx::query(
        "INSERT INTO nodes (tenant_id, id, drive_id, parent_id, kind, name, path, depth,
                            created_by)
         VALUES ($1, $2, $3, $4, 'file', 'f-' || $2::text,
                 text2ltree(replace($4::text, '-', '') || '.' || replace($2::text, '-', '')), 1,
                 'alice')",
    )
    .bind(tenant.as_uuid())
    .bind(id)
    .bind(drive)
    .bind(root)
    .execute(db.pool())
    .await
    .unwrap();
    NodeId::from_uuid(id)
}

async fn seed_blob(uow: &PgUnitOfWork, tenant: TenantId, n: u128) -> BlobId {
    let blob = Blob {
        id: BlobId::from_uuid(Uuid::from_u128(n)),
        tenant,
        locator: None,
        object_key: format!("t/x/{n:x}"),
        size: 10,
        refcount: 0,
        wrapped_dek: Some(vec![7; 40]),
        kek_version: KekVersion(1),
        cipher: Cipher::XChaCha20Poly1305,
        segment_size: 1 << 20,
        confidential: true,
        state: BlobState::Active,
        created_at: at(),
    };
    let mut tx = uow.begin().await.unwrap();
    tx.blobs().insert_or_get(&blob).await.unwrap();
    tx.commit().await.unwrap();
    blob.id
}

fn version(tenant: TenantId, node: NodeId, blob: BlobId, n: u128, number: u32) -> Version {
    Version {
        id: VersionId::from_uuid(Uuid::from_u128(n)),
        tenant,
        node,
        number,
        blob,
        size: u64::from(number) * 1000,
        mime_type: "text/plain".into(),
        label: (number == 2).then(|| "signed".to_owned()),
        keep_forever: number == 1,
        created_by: SubjectId::new("alice"),
        created_at: at(),
    }
}

async fn insert_version(db: &Database, v: &Version) {
    sqlx::query(
        "INSERT INTO versions (tenant_id, id, node_id, number, blob_id, size, mime_type, label,
                               keep_forever, created_by, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(v.tenant.as_uuid())
    .bind(v.id.as_uuid())
    .bind(v.node.as_uuid())
    .bind(i32::try_from(v.number).unwrap())
    .bind(v.blob.as_uuid())
    .bind(i64::try_from(v.size).unwrap())
    .bind(&v.mime_type)
    .bind(&v.label)
    .bind(v.keep_forever)
    .bind(v.created_by.as_str())
    .bind(v.created_at)
    .execute(db.pool())
    .await
    .unwrap();
}

/// Tenant A's file `0x100` with versions 1..=3 (`0x201..`, all on blob `0x300`), and tenant B.
struct Seeded {
    a: TenantId,
    b: TenantId,
    file: NodeId,
    versions: Vec<Version>,
    blob: BlobId,
}

async fn seed(db: &Database) -> Seeded {
    let uow = PgUnitOfWork::new(db);
    let (a, b) = (seed_tenant(db, 0xA).await, seed_tenant(db, 0xB).await);
    let file = seed_file(db, a, 0x100).await;
    let blob = seed_blob(&uow, a, 0x300).await;
    let mut versions = Vec::new();
    for number in 1..=3 {
        let v = version(a, file, blob, 0x200 + u128::from(number), number);
        insert_version(db, &v).await;
        versions.push(v);
    }
    Seeded {
        a,
        b,
        file,
        versions,
        blob,
    }
}

#[tokio::test]
async fn get_round_trips_within_the_tenant_only() {
    let Some(db) = fresh_db().await else { return };
    let s = seed(&db).await;
    let mut tx = PgUnitOfWork::new(&db).begin().await.unwrap();

    for v in &s.versions {
        assert_eq!(
            tx.version_history().get(s.a, v.id).await.unwrap().as_ref(),
            Some(v)
        );
    }
    let first = s.versions[0].id;
    assert_eq!(tx.version_history().get(s.b, first).await.unwrap(), None);
    let missing = VersionId::from_uuid(Uuid::from_u128(0xDEAD));
    assert_eq!(tx.version_history().get(s.a, missing).await.unwrap(), None);
}

#[tokio::test]
async fn list_pages_newest_first() {
    let Some(db) = fresh_db().await else { return };
    let s = seed(&db).await;
    let mut tx = PgUnitOfWork::new(&db).begin().await.unwrap();
    let numbers = |p: &[Version]| p.iter().map(|v| v.number).collect::<Vec<_>>();

    let all = tx
        .version_history()
        .list(s.a, s.file, &PageRequest::first(10))
        .await
        .unwrap();
    assert_eq!(numbers(&all.items), [3, 2, 1]);
    assert_eq!(all.next, None);
    assert_eq!(all.items[1], s.versions[1]);

    let first = tx
        .version_history()
        .list(s.a, s.file, &PageRequest::first(2))
        .await
        .unwrap();
    assert_eq!(numbers(&first.items), [3, 2]);
    let after = PageRequest::after(first.next.unwrap(), 2);
    let second = tx
        .version_history()
        .list(s.a, s.file, &after)
        .await
        .unwrap();
    assert_eq!(numbers(&second.items), [1]);
    assert_eq!(second.next, None);

    // Another tenant sees nothing; a cursor that is not a number is rejected.
    let foreign = tx
        .version_history()
        .list(s.b, s.file, &PageRequest::first(10))
        .await
        .unwrap();
    assert_eq!(foreign.items.len(), 0);
    let forged = PageRequest::after(PageCursor("x".into()), 2);
    assert!(
        tx.version_history()
            .list(s.a, s.file, &forged)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn counts_versions_per_blob_and_tenant() {
    let Some(db) = fresh_db().await else { return };
    let s = seed(&db).await;
    let mut tx = PgUnitOfWork::new(&db).begin().await.unwrap();

    assert_eq!(
        tx.version_history()
            .count_for_blob(s.a, s.blob)
            .await
            .unwrap(),
        3
    );
    assert_eq!(
        tx.version_history()
            .count_for_blob(s.b, s.blob)
            .await
            .unwrap(),
        0
    );
}
