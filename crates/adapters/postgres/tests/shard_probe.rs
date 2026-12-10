//! A shard's readiness probe against a real database (phase 8, T13): it checks on a connection
//! of its own, so a request pool with no free connection never marks the shard down and never
//! makes its tenants' transactions refused; a schema that is behind does.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::{HealthProbe, UnitOfWork};
use rustdrive_domain::shard::ShardId;
use rustdrive_postgres::shard_probe::{GuardedUnitOfWork, ShardHealth, ShardProbe};
use rustdrive_postgres::{Database, DbSettings, PgUnitOfWork, ShardIdentity};
use sqlx::Connection;

/// A fresh database, dropped again when the test ends (pass or fail).
struct TestDb {
    url: String,
    admin_url: String,
    name: String,
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let (url, name) = (self.admin_url.clone(), self.name.clone());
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
    let Ok(admin_url) = std::env::var("RUSTDRIVE_TEST_DATABASE_URL") else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL unset");
        return None;
    };
    let name = format!(
        "rd_test_shard_probe_{}_{}",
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
    Some(TestDb {
        url: format!("{base}/{name}"),
        admin_url,
        name,
    })
}

fn pool(url: &str, max_connections: u32) -> Database {
    Database::connect_lazy(&DbSettings {
        url: url.into(),
        max_connections,
    })
    .unwrap()
}

fn shard() -> ShardId {
    ShardId::parse("s1").unwrap()
}

/// Every connection of the request pool is taken: the check still answers, well within the
/// readiness timeout (2 s), and the shard's tenants are not refused.
#[tokio::test]
async fn a_saturated_pool_does_not_mark_the_shard_down() {
    let Some(test) = fresh_db().await else { return };
    let db = pool(&test.url, 1);
    db.migrate().await.unwrap();
    let health = ShardHealth::new(shard());
    let probe = ShardProbe::one_of_many(db.clone(), health.clone());
    let held = db.pool().acquire().await.unwrap();
    let answered = tokio::time::timeout(Duration::from_secs(1), probe.check()).await;
    assert!(
        matches!(answered, Ok(Ok(()))),
        "the probe used the request pool: {answered:?}"
    );
    assert!(health.is_usable());
    drop(held);
    let uow = GuardedUnitOfWork::new(Arc::new(PgUnitOfWork::new(&db)), health);
    assert!(uow.begin().await.is_ok());
}

/// A schema behind the binary is conclusive: the shard's tenants get `shard_unavailable`.
#[tokio::test]
async fn a_schema_behind_marks_the_shard_down() {
    let Some(test) = fresh_db().await else { return };
    let db = pool(&test.url, 1);
    let health = ShardHealth::new(shard());
    let probe = ShardProbe::one_of_many(db.clone(), health.clone());
    let err = probe.check().await.unwrap_err();
    assert!(err.0.contains("schema behind"), "{err}");
    assert!(!health.is_usable());
    let uow = GuardedUnitOfWork::new(Arc::new(PgUnitOfWork::new(&db)), health);
    let refused = uow.begin().await.err().unwrap();
    assert_eq!(
        refused.code(),
        rustdrive_application::ErrorCode::ShardUnavailable
    );
}

/// T13: the probe of a pool that checks its shard's identity checks it on its own connection.
/// A database that claimed nothing (or is another shard's) fails it naming both identities,
/// and the shard's tenants are refused; once the database is the configured shard, the next
/// probe clears the mismatch the pool recorded and transactions run again.
#[tokio::test]
async fn the_probe_checks_the_identity_and_clears_a_mismatch_once_it_is_right() {
    let Some(test) = fresh_db().await else { return };
    let admin = pool(&test.url, 1);
    admin.migrate().await.unwrap();
    let installation = uuid::Uuid::new_v4();
    let expected = ShardIdentity::claimed(shard(), Some(installation));
    let settings = DbSettings {
        url: test.url.clone(),
        max_connections: 2,
    };
    let db = Database::connect_shard_lazy(&settings, expected).unwrap();
    let health = ShardHealth::new(shard());
    let probe = ShardProbe::one_of_many(db.clone(), health.clone());
    let err = probe.check().await.unwrap_err();
    assert!(err.0.contains("expected shard s1 of installation"), "{err}");
    assert!(err.0.contains("found no identity"), "{err}");
    assert!(!health.is_usable());
    assert!(db.identity_mismatch().is_some(), "recorded for the pool");
    let uow = GuardedUnitOfWork::new(Arc::new(PgUnitOfWork::new(&db)), health.clone());
    let refused = uow.begin().await.err().unwrap();
    assert_eq!(
        refused.code(),
        rustdrive_application::ErrorCode::ShardUnavailable
    );

    // `rustdrive admin shard add s1` writes the identity.
    sqlx::query("SELECT rustdrive_claim_shard_identity('s1', $1)")
        .bind(installation)
        .execute(admin.pool())
        .await
        .unwrap();
    // Past the window in which one round's probes share an answer.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    probe.check().await.unwrap();
    assert!(health.is_usable());
    assert!(db.identity_mismatch().is_none(), "cleared by the probe");
    uow.begin().await.unwrap().rollback().await.unwrap();
}

/// T13 for a single database upgraded from phase 7 before `catalog init`: the pool tolerates a
/// database that claimed nothing, but one that claims another shard is still refused at
/// connect and by the probe, naming both identities.
#[tokio::test]
async fn a_tolerant_pool_serves_an_unclaimed_database_but_never_another_shards() {
    let Some(test) = fresh_db().await else { return };
    let admin = pool(&test.url, 1);
    admin.migrate().await.unwrap();
    let settings = DbSettings {
        url: test.url.clone(),
        max_connections: 2,
    };
    let s0 = ShardId::single();
    let tolerant =
        Database::connect_shard_lazy(&settings, ShardIdentity::claimed_or_unclaimed(s0.clone()))
            .unwrap();
    tolerant.check().await.unwrap();
    PgUnitOfWork::new(&tolerant)
        .begin()
        .await
        .unwrap()
        .rollback()
        .await
        .unwrap();
    tolerant.pool().close().await;

    sqlx::query("SELECT rustdrive_claim_shard_identity('s1', $1)")
        .bind(uuid::Uuid::new_v4())
        .execute(admin.pool())
        .await
        .unwrap();
    let crossed =
        Database::connect_shard_lazy(&settings, ShardIdentity::claimed_or_unclaimed(s0)).unwrap();
    let err = crossed.check().await.unwrap_err();
    assert!(
        err.0.contains("expected shard s0 (or no identity)"),
        "{err}"
    );
    assert!(err.0.contains("found shard s1"), "{err}");
    assert!(crossed.identity_mismatch().is_some());
    assert_eq!(crossed.pool().size(), 0, "no connection was admitted");
    admin.pool().close().await;
}
