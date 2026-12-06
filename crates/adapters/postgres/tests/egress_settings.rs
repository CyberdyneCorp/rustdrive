//! The tenant egress allowlist against PostgreSQL (`tenant_egress`, task 2.2, decision C6 of
//! phase 5): no row is every public host, `[]` none, a list round-trips, a replacement
//! overwrites, `null` restores "every public host", and tenants do not see each other's lists.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::UnitOfWork;
use rustdrive_domain::{EgressAllowlist, HostPattern, SubjectId, TenantId, Timestamp};
use rustdrive_postgres::{Database, DbSettings, PgUnitOfWork};
use sqlx::Connection;
use uuid::Uuid;

struct TestDb {
    db: Database,
    admin_url: String,
    name: String,
}

impl TestDb {
    async fn new() -> Option<Self> {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
        let name = format!(
            "rd_test_egress_{}_{}_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        );
        let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
        // `name` is `rd_test_egress_` plus digits and underscores, so interpolating it is safe.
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
        db.migrate().await.unwrap();
        Some(Self {
            db,
            admin_url,
            name,
        })
    }

    async fn drop(self) {
        self.db.pool().close().await;
        let mut admin = sqlx::PgConnection::connect(&self.admin_url).await.unwrap();
        let sql = format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.name);
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&mut admin)
            .await
            .unwrap();
    }
}

async fn seed_tenant(db: &Database) -> TenantId {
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
    TenantId::from_uuid(id)
}

fn only(entries: &[&str]) -> EgressAllowlist {
    let patterns = entries.iter().map(|e| HostPattern::parse(e).unwrap());
    EgressAllowlist::only(patterns.collect()).unwrap()
}

async fn read(uow: &PgUnitOfWork, tenant: TenantId) -> EgressAllowlist {
    let mut tx = uow.begin().await.unwrap();
    tx.egress_settings().allowlist(tenant).await.unwrap()
}

async fn write(uow: &PgUnitOfWork, tenant: TenantId, allowlist: &EgressAllowlist) {
    let mut tx = uow.begin().await.unwrap();
    let by = SubjectId::new("root");
    let at = Timestamp::now_utc();
    tx.egress_settings()
        .set_allowlist(tenant, allowlist, &by, at)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn allowlists_round_trip_per_tenant() {
    let Some(test) = TestDb::new().await else {
        eprintln!("RUSTDRIVE_TEST_DATABASE_URL unset: skipped");
        return;
    };
    let (acme, globex) = (seed_tenant(&test.db).await, seed_tenant(&test.db).await);
    let uow = PgUnitOfWork::new(&test.db);
    assert_eq!(read(&uow, acme).await, EgressAllowlist::any(), "no row");

    let list = only(&["hooks.example.com", "*.example.org"]);
    write(&uow, acme, &list).await;
    assert_eq!(read(&uow, acme).await, list);
    assert_eq!(read(&uow, globex).await, EgressAllowlist::any(), "isolated");

    let none = only(&[]);
    write(&uow, acme, &none).await;
    let stored = read(&uow, acme).await;
    assert_eq!(stored, none, "an empty list is not every host");
    assert!(!stored.allows("hooks.example.com"));

    write(&uow, acme, &EgressAllowlist::any()).await;
    assert_eq!(read(&uow, acme).await, EgressAllowlist::any());
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM tenant_egress")
        .fetch_one(test.db.pool())
        .await
        .unwrap();
    assert_eq!(rows, 1, "a replacement updates the tenant's row");
    test.drop().await;
}

#[tokio::test]
async fn an_uncommitted_change_is_not_kept() {
    let Some(test) = TestDb::new().await else {
        eprintln!("RUSTDRIVE_TEST_DATABASE_URL unset: skipped");
        return;
    };
    let tenant = seed_tenant(&test.db).await;
    let uow = PgUnitOfWork::new(&test.db);
    let mut tx = uow.begin().await.unwrap();
    let by = SubjectId::new("root");
    tx.egress_settings()
        .set_allowlist(tenant, &only(&[]), &by, Timestamp::now_utc())
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(read(&uow, tenant).await, EgressAllowlist::any());
    test.drop().await;
}
