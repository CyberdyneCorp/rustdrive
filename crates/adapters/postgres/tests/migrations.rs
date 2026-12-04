//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::{HealthProbe, UnitOfWork};
use rustdrive_domain::{EventKind, NewEvent, SubjectId, TenantId};
use rustdrive_postgres::{Database, DbSettings, MIGRATOR, PgUnitOfWork};
use sqlx::Connection;
use uuid::Uuid;

/// Inserts a bare tenant row (the tenant repository is not part of this crate yet).
async fn seed_tenant(db: &Database) -> TenantId {
    seed_tenant_n(db, 0xA).await
}

async fn seed_tenant_n(db: &Database, n: u128) -> TenantId {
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

async fn event_count(db: &Database) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM events")
        .fetch_one(db.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn every_phase_1_table_is_tenant_scoped() {
    let Some(db) = fresh_db().await else { return };
    db.migrate().await.unwrap();
    let tables = [
        "tenant_keks",
        "key_rotations",
        "drives",
        "drive_members",
        "blobs",
        "nodes",
        "node_stars",
        "versions",
        "uploads",
        "events",
        "jobs",
        "idempotency_keys",
        "audit_log",
        "audit_checkpoints",
    ];
    for table in tables {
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
    }
}

#[tokio::test]
async fn job_dedup_keys_are_scoped_to_the_tenant() {
    let Some(db) = fresh_db().await else { return };
    db.migrate().await.unwrap();
    let insert = |tenant: TenantId, id: u128| {
        sqlx::query(
            "INSERT INTO jobs (tenant_id, id, kind, max_attempts, dedup_key)
             VALUES ($1, $2, 'keys.rotate', 3, 'rotate')",
        )
        .bind(tenant.as_uuid())
        .bind(Uuid::from_u128(id))
        .execute(db.pool())
    };
    let a = seed_tenant_n(&db, 0xA).await;
    let b = seed_tenant_n(&db, 0xB).await;

    insert(a, 1).await.unwrap();
    insert(b, 2)
        .await
        .expect("another tenant may use the same key");
    let dup = insert(a, 3).await.unwrap_err();
    assert!(dup.to_string().contains("jobs_dedup"), "{dup}");
}

#[tokio::test]
async fn events_record_the_writing_transaction() {
    let Some(db) = fresh_db().await else { return };
    db.migrate().await.unwrap();
    let tenant = seed_tenant(&db).await;
    let uow = PgUnitOfWork::new(&db);

    let mut tx = uow.begin().await.unwrap();
    let event = NewEvent::new(
        tenant,
        EventKind::DriveCreated,
        Some(SubjectId::new("alice")),
    )
    .field("name", "Team")
    .audited();
    let seq = tx.events().append(&event).await.unwrap();
    tx.commit().await.unwrap();

    let (kind, audited, xid_type): (String, bool, String) =
        sqlx::query_as("SELECT kind, audited, pg_typeof(xid)::text FROM events WHERE seq = $1")
            .bind(seq.0)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(
        (kind.as_str(), audited, xid_type.as_str()),
        ("drive.created", true, "xid8")
    );
}

#[tokio::test]
async fn dropping_a_transaction_rolls_it_back() {
    let Some(db) = fresh_db().await else { return };
    db.migrate().await.unwrap();
    let tenant = seed_tenant(&db).await;
    let uow = PgUnitOfWork::new(&db);

    let mut tx = uow.begin().await.unwrap();
    tx.events()
        .append(&NewEvent::new(tenant, EventKind::DriveCreated, None))
        .await
        .unwrap();
    drop(tx);
    assert_eq!(event_count(&db).await, 0);

    let mut tx = uow.begin().await.unwrap();
    tx.events()
        .append(&NewEvent::new(tenant, EventKind::DriveCreated, None))
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(event_count(&db).await, 0);
}

#[tokio::test]
async fn stub_repositories_answer_not_implemented() {
    let Some(db) = fresh_db().await else { return };
    db.migrate().await.unwrap();
    let mut tx = PgUnitOfWork::new(&db).begin().await.unwrap();
    let err = tx
        .tree()
        .get(
            TenantId::from_uuid(Uuid::nil()),
            rustdrive_domain::NodeId::from_uuid(Uuid::nil()),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), rustdrive_application::ErrorCode::NotImplemented);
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

#[tokio::test]
async fn empty_database_has_every_migration_pending() {
    let Some(db) = fresh_db().await else { return };
    let status = db.status().await.unwrap();
    assert!(status.applied.is_empty());
    assert_eq!(status.pending.len(), MIGRATOR.iter().count());
    assert!(!status.is_current());
}

#[tokio::test]
async fn migrate_is_idempotent() {
    let Some(db) = fresh_db().await else { return };
    let first = db.migrate().await.unwrap();
    assert!(
        !first.is_empty(),
        "first run applies the bundled migrations"
    );
    assert!(db.status().await.unwrap().is_current());
    let second = db.migrate().await.unwrap();
    assert!(second.is_empty(), "second run applies nothing");
}

#[tokio::test]
async fn probe_requires_a_current_schema() {
    let Some(db) = fresh_db().await else { return };
    let err = db.check().await.unwrap_err().to_string();
    assert!(err.contains("rustdrive migrate"), "{err}");
    db.migrate().await.unwrap();
    db.check().await.unwrap();
}

#[tokio::test]
async fn probe_fails_without_leaking_the_url() {
    let db = Database::connect_lazy(&DbSettings {
        url: "postgres://user:hunter2@127.0.0.1:1/none".into(),
        max_connections: 1,
    })
    .unwrap();
    let err = db.check().await.unwrap_err().to_string();
    assert!(
        !err.contains("hunter2"),
        "probe error leaked the password: {err}"
    );
}
