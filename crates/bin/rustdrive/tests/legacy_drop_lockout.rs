//! `rustdrive migrate` and the drop of the legacy shard `rate_limits` and
//! `ipfs_worker_heartbeats` (phase 9, decision L21, task 7.1): like every migration, shard
//! migration 1210 is refused while the shard takes part in an online move (the lockout of
//! L9), naming the move, and nothing is dropped; once the move is torn down the same command
//! applies it.
//!
//! The shard starts as the previous release leaves it (every migration before 1210, a row in
//! each legacy table); the move's `move_replication` record is made by hand, as `preparing`
//! leaves it. Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases);
//! skipped when unset. The database is dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::process::{Command, Output};

use rustdrive_postgres::{Database, DbSettings, MIGRATOR};
use sqlx::migrate::Migrator;
use support::node::TestDatabase;
use uuid::Uuid;

const BIN: &str = env!("CARGO_BIN_EXE_rustdrive");
const DROP: i64 = 1210;

fn migrate(url: &str) -> Output {
    Command::new(BIN)
        .arg("migrate")
        .env_clear()
        .env("RUSTDRIVE_DATABASE__SHARDS__S0__URL", url)
        .output()
        .expect("run rustdrive")
}

async fn exec(db: &Database, sql: &str) {
    sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(db.pool())
        .await
        .unwrap();
}

async fn legacy_tables(db: &Database) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM pg_class
         WHERE oid IN (to_regclass('public.rate_limits'),
                       to_regclass('public.ipfs_worker_heartbeats'))",
    )
    .fetch_one(db.pool())
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn migrate_refuses_the_legacy_drop_while_an_online_move_runs() {
    let Ok(admin) = std::env::var("RUSTDRIVE_TEST_DATABASE_URL") else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL is unset");
        return;
    };
    let database = TestDatabase::new(&admin);
    let db = Database::connect_lazy(&DbSettings {
        url: database.url.clone(),
        max_connections: 2,
    })
    .unwrap();
    let before: Vec<_> = MIGRATOR
        .iter()
        .filter(|m| m.version < DROP)
        .cloned()
        .collect();
    Migrator::with_migrations(before)
        .run(db.pool())
        .await
        .unwrap();
    exec(
        &db,
        "INSERT INTO rate_limits (action, key, window_end, hits)
         VALUES ('link.password', 'link 198.51.100.7', now() + interval '1 minute', 1)",
    )
    .await;
    exec(
        &db,
        "INSERT INTO ipfs_worker_heartbeats (node_id, mode) VALUES ('worker-old', 'sidecar')",
    )
    .await;
    let (m, tenant) = (Uuid::now_v7(), Uuid::now_v7());
    let record = format!(
        "INSERT INTO move_replication (move_id, tenant_id, role)
         VALUES ('{m}', '{tenant}', 'destination')"
    );
    exec(&db, &record).await;

    let out = migrate(&database.url);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(!out.status.success(), "{text}");
    let refusal = format!("shard s0: failed: the shard takes part in online moves (move {m}");
    assert!(text.contains(&refusal), "{text}");
    assert!(text.contains("--abort-online-moves"), "{text}");
    assert_eq!(legacy_tables(&db).await, 2, "nothing dropped");

    exec(&db, "DELETE FROM move_replication").await;
    let out = migrate(&database.url);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "{text}");
    // 1210 first; shard migrations added later run in the same pass.
    assert!(text.contains("shard s0: applied [1210"), "{text}");
    assert_eq!(legacy_tables(&db).await, 0, "both dropped");
    db.pool().close().await;
}
