//! `UnitOfWork::begin_read` on Postgres (phase 7, S7). Without a replica pool it runs on the
//! primary for every consistency, sees committed rows, and ends without writing anything.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::{ReadConsistency, ReadTarget, UnitOfWork, WalPosition};
use rustdrive_domain::{Cipher, OrgId, Tenant, TenantId};
use rustdrive_postgres::{Database, DbSettings, PgUnitOfWork};
use sqlx::Connection;
use uuid::Uuid;

/// A fresh database, dropped again when the test ends (pass or fail).
struct TestDb {
    db: Database,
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
    let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
    let name = format!(
        "rd_test_read_tx_{}_{}_{}",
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
        max_connections: 2,
    })
    .unwrap();
    db.migrate().await.unwrap();
    Some(TestDb {
        db,
        admin_url,
        name,
    })
}

fn tenant(id: TenantId) -> Tenant {
    Tenant {
        id,
        org: OrgId::new("org-read-tx"),
        name: "Org".into(),
        short_id: "readtx000001".into(),
        cipher: Cipher::default(),
        kms_key_id: "k".into(),
        convergence_secret_wrapped: vec![0],
        locator_secret_wrapped: vec![0],
        object_secret_wrapped: vec![0],
        quota_bytes: None,
        created_at: time::OffsetDateTime::now_utc(),
    }
}

#[tokio::test]
async fn read_transactions_run_on_the_primary_without_a_replica() {
    let Some(test) = fresh_db().await else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL unset");
        return;
    };
    let uow = PgUnitOfWork::new(&test.db);
    let id = TenantId::from_uuid(Uuid::from_u128(0x7001));
    let mut tx = uow.begin().await.unwrap();
    tx.tenants().insert_if_absent(&tenant(id)).await.unwrap();
    tx.commit().await.unwrap();

    for consistency in [
        ReadConsistency::Primary,
        ReadConsistency::Eventual,
        ReadConsistency::AtLeast(WalPosition::new(u64::MAX)),
    ] {
        let mut read = uow.begin_read(consistency).await.unwrap();
        assert_eq!(read.target(), ReadTarget::Primary);
        let found = read.repos().tenants().get(id).await.unwrap();
        assert_eq!(found.map(|t| t.name), Some("Org".to_owned()));
        read.finish().await.unwrap();
    }
}

/// Finishing a read transaction rolls back: a write made through it by mistake is not kept,
/// and its connection goes back to the pool (two connections, five transactions).
#[tokio::test]
async fn finishing_a_read_transaction_keeps_nothing() {
    let Some(test) = fresh_db().await else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL unset");
        return;
    };
    let uow = PgUnitOfWork::new(&test.db);
    let id = TenantId::from_uuid(Uuid::from_u128(0x7002));
    for _ in 0..5 {
        let mut read = uow.begin_read(ReadConsistency::Eventual).await.unwrap();
        let tenants = read.repos().tenants();
        tenants.insert_if_absent(&tenant(id)).await.unwrap();
        assert!(tenants.get(id).await.unwrap().is_some());
        read.finish().await.unwrap();
    }
    let mut conn = test.db.pool().acquire().await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tenants")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(count, 0);
}
