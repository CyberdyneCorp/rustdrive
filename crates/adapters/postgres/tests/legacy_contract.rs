//! The contract step of phase 8's expand (phase 9, decision L21, task 7.1; phase-8 open
//! question 8): shard migration 1210 drops the legacy `rate_limits` and
//! `ipfs_worker_heartbeats`, which every node reads and writes in the catalog since phase 8
//! (decision T3).
//!
//! - the drop applies on a shard whose legacy tables still hold rows, in a single database
//!   whose `rustdrive_catalog` schema holds the catalog's tables of the same names, which stay
//!   with their rows and keep serving the limiter and the heartbeats;
//! - the move manifest names neither table;
//! - the migrate guard (what `rustdrive migrate` runs per shard) refuses the drop while the
//!   shard takes part in an online move, and applies it once the move is torn down;
//! - the offline query cache names neither table (it is built against a shard database).
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL`; skipped otherwise. Each test runs in its own fresh
//! database, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod moves_support;

use std::time::Duration;

use rustdrive_application::ports::{RateKey, RateLimiter as _};
use rustdrive_domain::{IpfsMode, Rate};
use rustdrive_postgres::catalog::CatalogDb;
use rustdrive_postgres::migrate_guard::{self, GuardError};
use rustdrive_postgres::moves::manifest;
use rustdrive_postgres::{IpfsHeartbeat, MIGRATOR, PgIpfsHeartbeats, PgRateLimiter};
use sqlx::migrate::Migrator;
use uuid::Uuid;

use moves_support::{TestDb, empty_db, execute};

/// The migration that drops the legacy tables.
const DROP: i64 = 1210;
const LEGACY: [&str; 2] = ["rate_limits", "ipfs_worker_heartbeats"];

/// A shard as the previous release leaves it: every migration before [`DROP`], the catalog
/// migrated into the same database, and a row in each legacy table and its catalog copy.
async fn previous_release() -> Option<(TestDb, CatalogDb)> {
    let db = empty_db().await?;
    let before: Vec<_> = MIGRATOR
        .iter()
        .filter(|m| m.version < DROP)
        .cloned()
        .collect();
    Migrator::with_migrations(before)
        .run(db.pool())
        .await
        .unwrap();
    let catalog = CatalogDb::within(&db);
    catalog.migrate().await.unwrap();
    for schema in ["public", "rustdrive_catalog"] {
        let window = format!(
            "INSERT INTO {schema}.rate_limits (action, key, window_end, hits)
             VALUES ('link.password', 'link 198.51.100.7', now() + interval '1 minute', 1)"
        );
        execute(&db, &window).await;
        let beat = format!(
            "INSERT INTO {schema}.ipfs_worker_heartbeats (node_id, mode)
             VALUES ('worker-old', 'sidecar')"
        );
        execute(&db, &beat).await;
    }
    Some((db, catalog))
}

/// Asserts that a run starting from the previous release applied [`DROP`] first, so later
/// shard migrations (applied in the same run) do not break these tests.
fn assert_drop_applied(applied: &[i64]) {
    assert_eq!(applied.first(), Some(&DROP), "{applied:?}");
    assert!(applied.iter().all(|v| *v >= DROP), "{applied:?}");
}

async fn on_shard(db: &TestDb, table: &str) -> bool {
    sqlx::query_scalar("SELECT to_regclass('public.' || $1) IS NOT NULL")
        .bind(table)
        .fetch_one(db.pool())
        .await
        .unwrap()
}

async fn rows(db: &TestDb, qualified: &str) -> i64 {
    // `qualified` is one of this file's literals.
    let sql = format!("SELECT count(*) FROM {qualified}");
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .fetch_one(db.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_drop_applies_with_rows_and_the_catalog_copies_keep_serving() {
    let Some((db, catalog)) = previous_release().await else {
        return;
    };
    for table in LEGACY {
        assert!(on_shard(&db, table).await, "{table} exists before 1210");
        assert_eq!(rows(&db, &format!("public.{table}")).await, 1);
    }

    assert_drop_applied(&db.migrate().await.unwrap());

    for table in LEGACY {
        assert!(
            !on_shard(&db, table).await,
            "{table} dropped from the shard"
        );
        let copy = format!("rustdrive_catalog.{table}");
        assert_eq!(rows(&db, &copy).await, 1, "{copy} keeps its row");
    }
    assert_eq!(
        manifest::check(db.pool()).await.unwrap(),
        Vec::<String>::new()
    );

    // The limiter and the heartbeats still work, on the catalog's tables.
    let limiter = PgRateLimiter::on_catalog(&catalog);
    let rate = Rate {
        burst: 1,
        per: Duration::from_mins(1),
    };
    let key = RateKey::new("link.open_failed", "198.51.100.8");
    limiter.require(&key, rate).await.unwrap();
    assert!(
        limiter.require(&key, rate).await.is_err(),
        "the window holds"
    );
    assert_eq!(rows(&db, "rustdrive_catalog.rate_limits").await, 2);
    let beats = PgIpfsHeartbeats::on_catalog(&catalog);
    let beat = IpfsHeartbeat {
        node_id: "worker-new".into(),
        mode: IpfsMode::Sidecar,
        endpoint: None,
    };
    beats.beat(&beat).await.unwrap();
    assert_eq!(
        rows(&db, "rustdrive_catalog.ipfs_worker_heartbeats").await,
        2
    );
    catalog.pool().close().await;
}

#[test]
fn the_manifest_names_neither_dropped_table() {
    for table in LEGACY {
        assert!(manifest::entry_of(table).is_none(), "{table} still listed");
    }
}

#[tokio::test]
async fn the_migrate_guard_refuses_the_drop_while_an_online_move_runs() {
    let Some((db, catalog)) = previous_release().await else {
        return;
    };
    catalog.pool().close().await;
    let (m, tenant) = (Uuid::now_v7(), Uuid::now_v7());
    let record = format!(
        "INSERT INTO move_replication (move_id, tenant_id, role)
         VALUES ('{m}', '{tenant}', 'source')"
    );
    execute(&db, &record).await;

    match migrate_guard::migrate_shard(&db).await {
        Err(GuardError::OnlineMoves(moves)) => {
            assert_eq!(moves.iter().map(|r| r.move_id).collect::<Vec<_>>(), [m]);
        }
        other => panic!("the drop was not refused: {other:?}"),
    }
    for table in LEGACY {
        assert!(
            on_shard(&db, table).await,
            "{table} kept while the move runs"
        );
        assert_eq!(rows(&db, &format!("public.{table}")).await, 1);
    }

    // Torn down: the same run drops them.
    execute(&db, "DELETE FROM move_replication").await;
    assert_drop_applied(&migrate_guard::migrate_shard(&db).await.unwrap());
    for table in LEGACY {
        assert!(!on_shard(&db, table).await, "{table} dropped");
    }
}

/// The offline query cache (`.sqlx`) is built against a shard database, which has neither
/// table since [`DROP`]: a compile-time checked query naming one would break the next
/// `cargo sqlx prepare`. The limiter and the heartbeats use run-time checked queries.
#[test]
fn the_offline_query_cache_names_no_dropped_table() {
    let cache = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.sqlx");
    let mut offenders = Vec::new();
    for entry in std::fs::read_dir(&cache).unwrap() {
        let path = entry.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        if LEGACY.iter().any(|table| text.contains(table)) {
            offenders.push(path.display().to_string());
        }
    }
    assert_eq!(offenders, Vec::<String>::new());
}
