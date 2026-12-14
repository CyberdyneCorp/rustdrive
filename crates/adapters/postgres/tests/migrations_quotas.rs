//! Quotas and usage metering's shard migrations (change `quotas-usage-metering`, task 1.1):
//! 1300 creates the four tables, 1301 gives every tenant its rows, 1302 folds the never
//! enforced `tenants.quota_bytes` into the operator override, 1303 builds
//! `versions_by_creator` concurrently.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL`; skipped otherwise. Each test runs in its own fresh
//! database, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod moves_support;

use std::time::{Duration, Instant};

use rustdrive_postgres::{Database, DbSettings, MIGRATOR};
use sqlx::Connection;
use sqlx::migrate::Migrator;
use uuid::Uuid;

use moves_support::{TestDb, empty_db};

const FIRST: i64 = 1300;
const OVERRIDE: i64 = 1302;

/// A shard migrated up to (not including) `version`.
async fn migrated_before(version: i64) -> Option<TestDb> {
    let db = empty_db().await?;
    let before: Vec<_> = MIGRATOR
        .iter()
        .filter(|m| m.version < version)
        .cloned()
        .collect();
    Migrator::with_migrations(before)
        .run(db.pool())
        .await
        .unwrap();
    Some(db)
}

/// A tenant row as the previous release stores it, with `quota` in `tenants.quota_bytes`.
async fn insert_tenant(db: &TestDb, n: u128, quota: Option<i64>) -> Uuid {
    let id = Uuid::from_u128(n);
    sqlx::query(
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                              locator_secret_wrapped, object_secret_wrapped, quota_bytes)
         VALUES ($1, 'org-' || $2, 'Org', $2, 'k', '\\x00', '\\x00', '\\x00', $3)",
    )
    .bind(id)
    .bind(format!("{n:x}"))
    .bind(quota)
    .execute(db.pool())
    .await
    .unwrap();
    id
}

#[derive(Debug, PartialEq, sqlx::FromRow)]
struct QuotaRow {
    plan: Option<String>,
    plan_status: String,
    plan_limit_bytes: Option<i64>,
    override_bytes: Option<i64>,
    override_reason: Option<String>,
    override_by: Option<String>,
}

async fn quota_row(db: &TestDb, tenant: Uuid) -> QuotaRow {
    sqlx::query_as(
        "SELECT plan, plan_status, plan_limit_bytes, override_bytes, override_reason, override_by
         FROM tenant_quotas WHERE tenant_id = $1",
    )
    .bind(tenant)
    .fetch_one(db.pool())
    .await
    .unwrap()
}

#[tokio::test]
async fn tenants_get_their_rows_and_quota_bytes_becomes_the_override() {
    let Some(db) = migrated_before(FIRST).await else {
        return;
    };
    let capped = insert_tenant(&db, 0xA1, Some(5_000)).await;
    let open = insert_tenant(&db, 0xA2, None).await;

    let applied = db.migrate().await.unwrap();
    assert_eq!(applied.first(), Some(&FIRST), "{applied:?}");
    for version in FIRST..=1303 {
        assert!(applied.contains(&version), "{version}: {applied:?}");
    }

    let row = quota_row(&db, capped).await;
    assert_eq!(row.override_bytes, Some(5_000));
    assert_eq!(
        row.override_reason.as_deref(),
        Some("migrated from tenants.quota_bytes")
    );
    assert_eq!(row.override_by.as_deref(), Some("migration:1302"));
    assert_eq!((row.plan, row.plan_limit_bytes), (None, None));
    assert_eq!(row.plan_status, "fallback");
    let row = quota_row(&db, open).await;
    assert_eq!(
        (row.override_bytes, row.override_reason),
        (None, None),
        "no quota, no override"
    );

    let usage: Vec<(Uuid, i64, i64, i16, bool)> = sqlx::query_as(
        "SELECT tenant_id, logical_bytes, reserved_bytes, level, reconciled_at IS NULL
         FROM tenant_usage ORDER BY tenant_id",
    )
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(
        usage,
        vec![(capped, 0, 0, 0, true), (open, 0, 0, 0, true)],
        "zero counters, never reconciled"
    );

    let valid: bool = sqlx::query_scalar(
        "SELECT i.indisvalid FROM pg_index i
         WHERE i.indexrelid = to_regclass('public.versions_by_creator')",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert!(valid, "versions_by_creator is built and valid");

    assert_eq!(
        db.migrate().await.unwrap(),
        Vec::<i64>::new(),
        "a second migrate applies nothing"
    );
    assert_eq!(quota_row(&db, capped).await.override_bytes, Some(5_000));
}

#[tokio::test]
async fn the_override_copy_waits_at_most_ten_seconds_for_its_lock() {
    let Some(db) = migrated_before(OVERRIDE).await else {
        return;
    };
    insert_tenant(&db, 0xB1, Some(7)).await;
    sqlx::query(
        "INSERT INTO tenant_quotas (tenant_id) SELECT id FROM tenants ON CONFLICT DO NOTHING",
    )
    .execute(db.pool())
    .await
    .unwrap();
    let mut holder = sqlx::PgConnection::connect(&db.url).await.unwrap();
    sqlx::query("BEGIN").execute(&mut holder).await.unwrap();
    sqlx::query("LOCK TABLE tenant_quotas IN ACCESS EXCLUSIVE MODE")
        .execute(&mut holder)
        .await
        .unwrap();

    let started = Instant::now();
    let err = db.migrate().await.unwrap_err().to_string();
    let waited = started.elapsed();
    assert!(err.contains("lock timeout"), "{err}");
    assert!(
        (Duration::from_secs(9)..Duration::from_secs(20)).contains(&waited),
        "waited {waited:?}"
    );

    sqlx::query("ROLLBACK").execute(&mut holder).await.unwrap();
    holder.close().await.unwrap();
    // A failed run keeps sqlx's migration lock on its pooled session: the next `rustdrive
    // migrate` is a new process, so retry on a new pool.
    db.pool().close().await;
    let retry = Database::connect_lazy(&DbSettings {
        url: db.url.clone(),
        max_connections: 2,
    })
    .unwrap();
    let applied = retry.migrate().await.unwrap();
    assert_eq!(applied.first(), Some(&OVERRIDE), "{applied:?}");
    let copied: Option<i64> =
        sqlx::query_scalar("SELECT override_bytes FROM tenant_quotas LIMIT 1")
            .fetch_one(retry.pool())
            .await
            .unwrap();
    assert_eq!(copied, Some(7));
    retry.pool().close().await;
}
