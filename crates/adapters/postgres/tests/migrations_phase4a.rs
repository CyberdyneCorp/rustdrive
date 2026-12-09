//! The phase-4a schema (migrations 0700 to 0704). Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role
//! allowed to create databases); skipped otherwise. Each test runs in its own fresh database.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::borrow::Cow;

use rustdrive_application::UnitOfWork;
use rustdrive_domain::{DriveSlug, TenantId};
use rustdrive_postgres::{Database, DbSettings, MIGRATOR, PgUnitOfWork};
use sqlx::Connection;
use sqlx::migrate::Migrator;
use uuid::Uuid;

const TABLES: [&str; 5] = [
    "access_keys",
    "bucket_aliases",
    "dav_locks",
    "s3_multipart_uploads",
    "s3_multipart_parts",
];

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
        "rd_test_p4a_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    );
    let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
    // `name` is `rd_test_p4a_` plus digits and underscores, so interpolating it is safe.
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

/// A drive and its root folder, inserted raw (without a slug once 0700 is applied, so the
/// trigger fills it). Returns the drive and root IDs.
async fn seed_drive(db: &Database, tenant: Uuid, kind: &str, name: &str) -> (Uuid, Uuid) {
    let (drive, root) = (Uuid::now_v7(), Uuid::now_v7());
    let mut tx = db.pool().begin().await.unwrap();
    sqlx::query(
        "INSERT INTO drives (tenant_id, id, kind, owner_id, name, root_id, created_by)
         VALUES ($1, $2, $4, CASE WHEN $4 = 'personal' THEN 'alice' END, $5, $3, 'alice')",
    )
    .bind(tenant)
    .bind(drive)
    .bind(root)
    .bind(kind)
    .bind(name)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO nodes (tenant_id, id, drive_id, kind, name, path, depth, created_by)
         VALUES ($1, $3, $2, 'folder', 'root', text2ltree(replace($3::text, '-', '')), 0,
                 'alice')",
    )
    .bind(tenant)
    .bind(drive)
    .bind(root)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    (drive, root)
}

async fn slug_of(db: &Database, drive: Uuid) -> String {
    sqlx::query_scalar("SELECT slug FROM drives WHERE id = $1")
        .bind(drive)
        .fetch_one(db.pool())
        .await
        .unwrap()
}

async fn count_rows(db: &Database, table: &str) -> i64 {
    // `table` is one of this file's literals.
    let sql = format!("SELECT count(*) FROM {table}");
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .fetch_one(db.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn every_phase_4a_table_is_tenant_scoped() {
    let Some(db) = fresh_db().await else { return };
    db.migrate().await.unwrap();
    for table in TABLES {
        let has_tenant: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM information_schema.columns
                            WHERE table_name = $1 AND column_name = 'tenant_id'
                              AND is_nullable = 'NO')",
        )
        .bind(table)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert!(has_tenant, "{table} lacks a NOT NULL tenant_id");
        let foreign_keys: Vec<String> = sqlx::query_scalar(
            "SELECT pg_get_constraintdef(oid) FROM pg_constraint
             WHERE conrelid = $1::regclass AND contype = 'f'",
        )
        .bind(table)
        .fetch_all(db.pool())
        .await
        .unwrap();
        assert!(!foreign_keys.is_empty(), "{table} has no foreign key");
        for fk in &foreign_keys {
            assert!(fk.starts_with("FOREIGN KEY (tenant_id"), "{table}: {fk}");
        }
    }
    let unscoped: Vec<String> = sqlx::query_scalar(
        "SELECT indexname FROM pg_indexes
         WHERE tablename = ANY($1) AND indexdef NOT LIKE '%(tenant_id%' ORDER BY indexname",
    )
    .bind(&TABLES[..])
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(
        unscoped,
        [
            // Requests name no tenant: the key ID finds it (decision C2).
            "access_keys_pkey",
            // The sweeps run across tenants.
            "dav_locks_expiry",
            "s3_multipart_uploads_expiry",
        ]
    );
}

/// Deleting a node deletes the credentials scoped to it, the aliases naming it, its locks and
/// the multipart uploads targeting it (with their parts).
#[tokio::test]
async fn phase_4a_rows_go_with_their_node() {
    let Some(db) = fresh_db().await else { return };
    db.migrate().await.unwrap();
    let tenant = seed_tenant(&db).await;
    let (_, root) = seed_drive(&db, tenant, "shared", "Finance").await;
    let upload = Uuid::now_v7();
    let token = format!("urn:uuid:{}", Uuid::now_v7());
    let statements = [
        "INSERT INTO access_keys (key_id, tenant_id, subject_id, kind, label, root_node_id,
                                  password_hash)
         VALUES ('RDKABCDEFGHIJKLMNOPQ', $1, 'alice', 'webdav', 'laptop', $2, '$argon2id$x')",
        "INSERT INTO bucket_aliases (tenant_id, name, node_id, created_by)
         VALUES ($1, 'invoices', $2, 'alice')",
        "INSERT INTO dav_locks (tenant_id, token, node_id, owner_id, scope, depth, expires_at)
         VALUES ($1, $4, $2, 'alice', 'exclusive', 'infinity', now() + interval '1 hour')",
        "INSERT INTO s3_multipart_uploads (tenant_id, id, root_id, object_key, dek_wrapped,
                                           kek_version, created_by, expires_at)
         VALUES ($1, $3, $2, 'a/b.bin', '\\x00', 1, 'alice', now() + interval '1 day')",
        "INSERT INTO s3_multipart_parts (tenant_id, upload_id, part_number, size, etag,
                                         staging_key)
         VALUES ($1, $3, 1, 5, 'etag', 'staging/1')",
    ];
    for sql in statements {
        sqlx::query(sql)
            .bind(tenant)
            .bind(root)
            .bind(upload)
            .bind(&token)
            .execute(db.pool())
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    // Drive and root reference each other (deferred), so both go in one transaction.
    let mut tx = db.pool().begin().await.unwrap();
    sqlx::query("DELETE FROM nodes WHERE tenant_id = $1 AND id = $2")
        .bind(tenant)
        .bind(root)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("DELETE FROM drives WHERE tenant_id = $1 AND root_id = $2")
        .bind(tenant)
        .bind(root)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    for table in TABLES {
        assert_eq!(count_rows(&db, table).await, 0, "{table}");
    }
}

#[tokio::test]
async fn phase_4a_constraints_reject_invalid_rows() {
    let Some(db) = fresh_db().await else { return };
    db.migrate().await.unwrap();
    let tenant = seed_tenant(&db).await;
    let (_, root) = seed_drive(&db, tenant, "shared", "Finance").await;
    let invalid = [
        // A malformed key ID.
        "INSERT INTO access_keys (key_id, tenant_id, subject_id, kind, label, password_hash)
         VALUES ('AKIA0000', $1, 'alice', 'webdav', 'x', 'h')",
        // An S3 key without its sealed secret.
        "INSERT INTO access_keys (key_id, tenant_id, subject_id, kind, label, password_hash)
         VALUES ('RDKABCDEFGHIJKLMNOPQ', $1, 'alice', 's3', 'x', 'h')",
        // `personal` is never an alias.
        "INSERT INTO bucket_aliases (tenant_id, name, node_id, created_by)
         VALUES ($1, 'personal', $2, 'alice')",
        // A lock depth of 1 does not exist in WebDAV locking.
        "INSERT INTO dav_locks (tenant_id, token, node_id, owner_id, scope, depth, expires_at)
         VALUES ($1, 'urn:uuid:00000000-0000-0000-0000-000000000000', $2, 'alice', 'shared',
                 '1', now())",
        // A drive slug must be a valid bucket name.
        "UPDATE drives SET slug = 'Bad_Slug' WHERE tenant_id = $1",
    ];
    for sql in invalid {
        let err = sqlx::query(sql)
            .bind(tenant)
            .bind(root)
            .execute(db.pool())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("constraint"), "{sql}: {err}");
    }
}

/// The SQL slug derivation the backfill and the trigger use is the domain's.
#[tokio::test]
async fn sql_slugs_match_the_domain() {
    let Some(db) = fresh_db().await else { return };
    db.migrate().await.unwrap();
    let names = [
        "Docs",
        "Team Docs",
        "  Équipe -- Ventes!  ",
        "É",
        "ab",
        "Personal",
        "personal stuff",
        "2026 Q1 / Reports & Plans",
        &"x".repeat(80),
        &format!("{}-tail", "a".repeat(49)),
    ];
    for name in names {
        let sql: String = sqlx::query_scalar("SELECT drive_slug_base($1)")
            .bind(name)
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(sql, DriveSlug::from_name(name).as_str(), "{name:?}");
        DriveSlug::parse(sql).unwrap();
    }
}

/// Drives that exist before 0700 get unique slugs in creation order; personal drives get
/// `personal-<id>`; drives inserted afterwards without a slug get the next free one.
#[tokio::test]
async fn the_backfill_gives_every_drive_a_unique_slug() {
    let Some(db) = fresh_db().await else { return };
    let before: Vec<_> = MIGRATOR
        .iter()
        .filter(|m| m.version < 700)
        .cloned()
        .collect();
    let phase_3 = Migrator {
        migrations: Cow::Owned(before),
        ..Migrator::DEFAULT
    };
    phase_3.run(db.pool()).await.unwrap();
    let tenant = seed_tenant(&db).await;
    let other = seed_tenant(&db).await;
    let mut drives = Vec::new();
    for name in ["Docs", "Docs 2", "docs", "É", "Personal"] {
        drives.push(seed_drive(&db, tenant, "shared", name).await.0);
    }
    let (personal, _) = seed_drive(&db, tenant, "personal", "My Drive").await;
    let (elsewhere, _) = seed_drive(&db, other, "shared", "Docs").await;
    db.migrate().await.unwrap();
    let mut slugs = Vec::new();
    for drive in &drives {
        slugs.push(slug_of(&db, *drive).await);
    }
    assert_eq!(
        slugs,
        ["docs", "docs-2", "docs-3", "drive", "shared-personal"]
    );
    assert_eq!(
        slug_of(&db, personal).await,
        format!("personal-{}", personal.simple())
    );
    assert_eq!(
        slug_of(&db, elsewhere).await,
        "docs",
        "slugs are per tenant"
    );
    let (later, _) = seed_drive(&db, tenant, "shared", "Docs").await;
    assert_eq!(slug_of(&db, later).await, "docs-4");
}

#[tokio::test]
async fn migrate_is_idempotent_through_phase_4a() {
    let Some(db) = fresh_db().await else { return };
    db.migrate().await.unwrap();
    db.migrate().await.unwrap();
    assert!(db.status().await.unwrap().is_current());
}

/// What `create_shared_drive` steps over to find a free slug, and the lookup by slug.
#[tokio::test]
async fn the_drive_repository_finds_slugs() {
    let Some(db) = fresh_db().await else { return };
    db.migrate().await.unwrap();
    let tenant = seed_tenant(&db).await;
    let other = seed_tenant(&db).await;
    for name in ["Docs", "Docs", "Docs 2 x", "Docsy", "Docs"] {
        seed_drive(&db, tenant, "shared", name).await;
    }
    let (elsewhere, _) = seed_drive(&db, other, "shared", "Docs").await;
    let uow = PgUnitOfWork::new(&db);
    let mut tx = uow.begin().await.unwrap();
    let t = TenantId::from_uuid(tenant);
    let base = DriveSlug::from_name("Docs");
    let mut like: Vec<String> = tx
        .drives()
        .slugs_like(t, &base)
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.as_str().to_owned())
        .collect();
    like.sort();
    assert_eq!(like, ["docs", "docs-2", "docs-3"]);
    let found = tx
        .drives()
        .by_slug(t, &DriveSlug::parse("docs-2").unwrap())
        .await;
    assert_eq!(found.unwrap().unwrap().name, "Docs");
    let theirs = DriveSlug::parse(slug_of(&db, elsewhere).await).unwrap();
    assert_eq!(theirs.as_str(), "docs");
    let missing = tx
        .drives()
        .by_slug(t, &DriveSlug::parse("nothing").unwrap())
        .await;
    assert_eq!(missing.unwrap(), None);
}
