//! The phase-7 settings as the served binary reads them (W1-CORE): `gc.*`,
//! `database.replica_*`, `database.lock_connections` and the `observability` telemetry keys.
//!
//! The startup checks need no services. The lock-pool case needs `RUSTDRIVE_TEST_DATABASE_URL`
//! (and `psql`) and `RUSTDRIVE_CONFORMANCE_ENDPOINT`, and is skipped when either is unset.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::net::TcpListener;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use support::issuer::TestIssuer;
use support::node::{Cluster, TestDatabase};

const BIN: &str = env!("CARGO_BIN_EXE_rustdrive");

/// What a worker needs to pass the settings check; nothing is reachable at these addresses.
const WORKER: &[(&str, &str)] = &[
    ("RUSTDRIVE_DATABASE__URL", "postgres://127.0.0.1:1/unused"),
    ("RUSTDRIVE_BLOB__ENDPOINT", "http://127.0.0.1:1"),
    ("RUSTDRIVE_BLOB__ALLOW_HTTP", "true"),
    ("RUSTDRIVE_BLOB__ACCESS_KEY_ID", "rustdrive"),
    ("RUSTDRIVE_BLOB__SECRET_ACCESS_KEY", "rustdrive-dev-secret"),
];

fn serve_worker(extra: &[(&str, &str)], dir: &std::path::Path) -> Output {
    Command::new(BIN)
        .args(["serve", "--role", "worker"])
        .current_dir(dir)
        .env_clear()
        .envs(WORKER.iter().chain(extra).copied())
        .output()
        .expect("run rustdrive")
}

fn refused(extra: &[(&str, &str)], dir: &std::path::Path) -> String {
    let out = serve_worker(extra, dir);
    assert!(!out.status.success(), "the worker started");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn enforcing_gc_needs_a_day_of_grace() {
    let dir = tempfile::tempdir().unwrap();
    let err = refused(
        &[
            ("RUSTDRIVE_GC__MODE", "enforce"),
            ("RUSTDRIVE_GC__GRACE_HOURS", "1"),
        ],
        dir.path(),
    );
    assert!(
        err.contains("gc.grace_hours") && err.contains("24"),
        "{err}"
    );

    let err = refused(&[("RUSTDRIVE_GC__MODE", "sweep")], dir.path());
    assert!(err.contains("gc.mode"), "{err}");
    let err = refused(&[("RUSTDRIVE_GC__BATCH", "0")], dir.path());
    assert!(err.contains("gc.batch"), "{err}");
}

#[test]
fn the_sentry_dsn_is_read_from_its_file_and_never_printed() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("dsn"), "not-a-dsn-hunter2\n").unwrap();
    let err = refused(
        &[("RUSTDRIVE_OBSERVABILITY__SENTRY_DSN_FILE", "dsn")],
        dir.path(),
    );
    assert!(err.contains("observability.sentry_dsn"), "{err}");
    assert!(!err.contains("hunter2"), "{err}");

    std::fs::write(
        dir.path().join("rustdrive.toml"),
        "[observability]\nsentry_dsn = \"https://hunter2@sentry.example.com/1\"\n",
    )
    .unwrap();
    let out = Command::new(BIN)
        .args(["--config", "rustdrive.toml", "serve", "--role", "worker"])
        .current_dir(dir.path())
        .env_clear()
        .envs(WORKER.iter().copied())
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(
        err.contains("observability.sentry_dsn holds a secret"),
        "{err}"
    );
    assert!(!err.contains("hunter2"), "{err}");
}

#[test]
fn the_replica_url_is_read_from_its_file_and_never_printed() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("replica"),
        "mysql://rd:hunter2@replica/rd\n",
    )
    .unwrap();
    let err = refused(
        &[("RUSTDRIVE_DATABASE__REPLICA_URL_FILE", "replica")],
        dir.path(),
    );
    assert!(err.contains("database.replica_url"), "{err}");
    assert!(!err.contains("hunter2"), "{err}");

    let err = refused(
        &[("RUSTDRIVE_DATABASE__REPLICA_MAX_WAIT_MS", "60000")],
        dir.path(),
    );
    assert!(err.contains("database.replica_max_wait_ms"), "{err}");
}

#[test]
fn telemetry_settings_are_checked_at_startup() {
    let dir = tempfile::tempdir().unwrap();
    let err = refused(
        &[("RUSTDRIVE_OBSERVABILITY__OTLP_ENDPOINT", "otel:4317")],
        dir.path(),
    );
    assert!(err.contains("observability.otlp_endpoint"), "{err}");
    let err = refused(
        &[("RUSTDRIVE_OBSERVABILITY__TRACE_SAMPLE_RATIO", "2")],
        dir.path(),
    );
    assert!(err.contains("observability.trace_sample_ratio"), "{err}");
    let err = refused(&[("RUSTDRIVE_DATABASE__LOCK_CONNECTIONS", "1")], dir.path());
    assert!(err.contains("database.lock_connections"), "{err}");
}

/// The advisory-lock namespace of singletons (`postgres/src/singleton.rs`).
const SINGLETON_NAMESPACE: u32 = 0x5244_0001;

/// The lock key of a singleton name (FNV-1a, 31 bits), as `postgres/src/singleton.rs` computes
/// it.
fn lock_key(name: &str) -> u32 {
    let hash = name.bytes().fold(0x811c_9dc5_u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    });
    hash & 0x7fff_ffff
}

/// The singleton locks held in `database`, by key.
fn held_singleton_keys(database_url: &str) -> Vec<u32> {
    let sql = format!(
        "SELECT objid FROM pg_locks WHERE locktype = 'advisory' AND granted \
         AND classid = {SINGLETON_NAMESPACE} AND objsubid = 2 \
         AND database = (SELECT oid FROM pg_database WHERE datname = current_database())"
    );
    let out = Command::new("psql")
        .arg(database_url)
        .args(["-At", "-c", &sql])
        .output()
        .expect("psql is needed");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

/// S3c: one worker leads every singleton, the phase-7 placeholders included, with a work pool
/// far smaller than the number of singletons, because the locks hold connections of their own
/// pool (`database.lock_connections`).
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_leads_every_singleton_on_its_own_lock_pool() {
    let (Ok(admin_url), Ok(s3)) = (
        std::env::var("RUSTDRIVE_TEST_DATABASE_URL"),
        std::env::var("RUSTDRIVE_CONFORMANCE_ENDPOINT"),
    ) else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL or RUSTDRIVE_CONFORMANCE_ENDPOINT unset");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
    let mut cluster =
        Cluster::new(TestDatabase::new(&admin_url), &s3, &issuer.url, dir.path()).await;
    let work_pool = 8;
    cluster.set(
        "RUSTDRIVE_DATABASE__MAX_CONNECTIONS",
        &work_pool.to_string(),
    );
    cluster.set("RUSTDRIVE_JOBS__CONCURRENCY", "2");
    let _node = cluster.start("api,worker").await;

    let phase7: Vec<u32> = ["blob.gc", "blob.reconcile", "audit.verify"]
        .into_iter()
        .map(lock_key)
        .collect();
    let start = Instant::now();
    loop {
        let held = held_singleton_keys(cluster.database_url());
        if phase7.iter().all(|key| held.contains(key)) && held.len() > work_pool {
            eprintln!("{} singleton locks held", held.len());
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "held singleton locks: {held:?}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}
