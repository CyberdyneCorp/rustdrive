//! The phase-8 settings as the served binary reads them (W1-CORE, decision T15):
//! `database.catalog`, `database.shards.<id>`, `worker.shards` and `move.*`.
//!
//! The startup checks need no services. The served cases need `RUSTDRIVE_TEST_DATABASE_URL`
//! (and `psql`) and `RUSTDRIVE_CONFORMANCE_ENDPOINT`, and are skipped when either is unset.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

use rustdrive_client::Client;
use rustdrive_client::types::PageQuery;
use support::issuer::TestIssuer;
use support::node::{Cluster, TestDatabase};

const BIN: &str = env!("CARGO_BIN_EXE_rustdrive");

/// What a worker needs besides its database to pass the settings check; nothing is reachable.
const STORAGE: &[(&str, &str)] = &[
    ("RUSTDRIVE_BLOB__ENDPOINT", "http://127.0.0.1:1"),
    ("RUSTDRIVE_BLOB__ALLOW_HTTP", "true"),
    ("RUSTDRIVE_BLOB__ACCESS_KEY_ID", "rustdrive"),
    ("RUSTDRIVE_BLOB__SECRET_ACCESS_KEY", "rustdrive-dev-secret"),
];

fn rustdrive(args: &[&str], env: &[(&str, &str)], dir: &Path) -> Output {
    Command::new(BIN)
        .args(args)
        .current_dir(dir)
        .env_clear()
        .envs(STORAGE.iter().chain(env).copied())
        .output()
        .expect("run rustdrive")
}

/// The error a worker refuses to start with.
fn refused(env: &[(&str, &str)], dir: &Path) -> String {
    let out = rustdrive(&["serve", "--role", "worker"], env, dir);
    assert!(!out.status.success(), "the worker started");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Writes a connection-string file holding the password `hunter2`.
fn url_file(dir: &Path, name: &str, url: &str) -> String {
    std::fs::write(dir.join(name), format!("{url}\n")).unwrap();
    name.to_owned()
}

#[test]
fn both_database_forms_are_refused_naming_both_settings() {
    let dir = tempfile::tempdir().unwrap();
    let s0 = url_file(dir.path(), "s0", "postgres://rd:hunter2@127.0.0.1:1/s0");
    let err = refused(
        &[
            (
                "RUSTDRIVE_DATABASE__URL",
                "postgres://rd:hunter2@127.0.0.1:1/rd",
            ),
            ("RUSTDRIVE_DATABASE__SHARDS__S0__URL_FILE", &s0),
        ],
        dir.path(),
    );
    assert!(
        err.contains("database.url") && err.contains("database.shards.s0.url_file"),
        "{err}"
    );
    assert!(!err.contains("hunter2"), "{err}");
}

#[test]
fn a_shard_id_outside_the_grammar_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let url = url_file(dir.path(), "url", "postgres://rd:hunter2@127.0.0.1:1/rd");
    // `S_1` lower-cases to `s_1`, which has a character the grammar forbids.
    let err = refused(
        &[("RUSTDRIVE_DATABASE__SHARDS__S_1__URL_FILE", &url)],
        dir.path(),
    );
    assert!(err.contains("invalid shard ID"), "{err}");
    assert!(!err.contains("hunter2"), "{err}");
}

#[test]
fn every_shard_connection_is_read_from_its_file_and_never_printed() {
    let dir = tempfile::tempdir().unwrap();
    let s0 = url_file(dir.path(), "s0", "postgres://rd:hunter2@127.0.0.1:1/s0");
    let s1 = url_file(dir.path(), "s1", "postgres://rd:hunter2@127.0.0.1:1/s1");
    let audit = url_file(
        dir.path(),
        "s1-audit",
        "postgres://au:hunter2@127.0.0.1:1/s1",
    );
    let replica = url_file(
        dir.path(),
        "s1-replica",
        "mysql://rd:hunter2@127.0.0.1:1/s1",
    );
    let catalog = url_file(dir.path(), "catalog", "postgres://ca:hunter2@127.0.0.1:1/c");
    let env = [
        ("RUSTDRIVE_DATABASE__CATALOG__URL_FILE", catalog.as_str()),
        ("RUSTDRIVE_DATABASE__SHARDS__S0__URL_FILE", &s0),
        ("RUSTDRIVE_DATABASE__SHARDS__S1__URL_FILE", &s1),
        ("RUSTDRIVE_DATABASE__SHARDS__S1__AUDIT_URL_FILE", &audit),
        ("RUSTDRIVE_DATABASE__SHARDS__S1__REPLICA_URL_FILE", &replica),
    ];
    // Every file was read: the replica's is checked, and named without its value.
    let err = refused(&env, dir.path());
    assert!(err.contains("database.shards.s1.replica_url"), "{err}");
    assert!(!err.contains("hunter2"), "{err}");

    let missing = refused(
        &[("RUSTDRIVE_DATABASE__SHARDS__S1__URL_FILE", "no-such-file")],
        dir.path(),
    );
    assert!(
        missing.contains("cannot read database.shards.s1.url_file"),
        "{missing}"
    );
}

#[test]
fn shard_connection_strings_are_refused_in_the_config_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("rustdrive.toml"),
        "[database.shards.s1]\nurl = \"postgres://rd:hunter2@db1/rd\"\n",
    )
    .unwrap();
    let out = rustdrive(
        &["--config", "rustdrive.toml", "serve", "--role", "worker"],
        &[],
        dir.path(),
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(
        err.contains("database.shards.s1.url holds a secret"),
        "{err}"
    );
    assert!(err.contains("RUSTDRIVE_DATABASE__SHARDS__S1__URL"), "{err}");
    assert!(!err.contains("hunter2"), "{err}");
}

#[test]
fn worker_shards_and_move_bounds_are_checked_at_startup() {
    let dir = tempfile::tempdir().unwrap();
    let db = ("RUSTDRIVE_DATABASE__URL", "postgres://127.0.0.1:1/unused");
    let err = refused(&[db, ("RUSTDRIVE_WORKER__SHARDS", "[s1]")], dir.path());
    assert!(err.contains("worker.shards"), "{err}");
    let err = refused(&[db, ("RUSTDRIVE_MOVE__COPY_BATCH_ROWS", "0")], dir.path());
    assert!(err.contains("move.copy_batch_rows"), "{err}");
    let err = refused(
        &[db, ("RUSTDRIVE_TENANCY__PLACEMENT", "random")],
        dir.path(),
    );
    assert!(err.contains("tenancy.placement"), "{err}");
}

/// The single-database form is shard `s0`; the shard form with one shard serves the same
/// node: it migrates and answers requests with only `database.shards.s0.url_file` set.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_configured_with_shard_s0_from_a_file_serves_requests() {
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
    let file = dir.path().join("s0-url");
    std::fs::write(&file, format!("{}\n", cluster.database_url())).unwrap();
    cluster.unset("RUSTDRIVE_DATABASE__URL");
    cluster.set(
        "RUSTDRIVE_DATABASE__SHARDS__S0__URL_FILE",
        file.to_str().unwrap(),
    );
    let migrate = cluster.run(&["migrate"]);
    assert!(migrate.status.success(), "{migrate:?}");
    // The shard form checks that the database claims shard `s0` (T13): `catalog init` writes
    // the installation and the shard's identity, as an operator moving to the shard form does.
    let init = cluster.run(&["admin", "catalog", "init"]);
    assert!(init.status.success(), "{init:?}");
    let node = cluster.start("api").await;
    let token = issuer.member_token("user-1", "org-sharded", Duration::from_secs(600));
    let client = Client::new(&node.url()).unwrap().with_token(token);
    let drives = client.list_drives(&PageQuery::default()).await.unwrap();
    assert_eq!(drives.drives.len(), 1, "{drives:?}");
}
