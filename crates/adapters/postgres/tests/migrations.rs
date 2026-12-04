//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::HealthProbe;
use rustdrive_postgres::{Database, DbSettings, MIGRATOR};
use sqlx::Connection;

async fn fresh_db() -> Option<Database> {
    let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
    let name = format!(
        "rd_test_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
    // `name` is `rd_test_` plus digits, so interpolating it is safe.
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
