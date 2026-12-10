//! The phase-9 settings as the served binary reads them (W1-CORE, task 1.2; decisions L12 and
//! L22): `move.online.*` and each shard's `replication_url` and `move_admin_url`.
//!
//! The startup checks need no services: each case starts a worker whose database is
//! unreachable and reads the error it refuses to start with. A case whose phase-9 settings
//! pass also sets an invalid `identity.resource_url`, which is checked after them, so the
//! worker still stops before serving and names that setting instead.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::path::Path;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_rustdrive");

/// What a worker needs besides its database to pass the settings check; nothing is reachable.
const STORAGE: &[(&str, &str)] = &[
    ("RUSTDRIVE_BLOB__ENDPOINT", "http://127.0.0.1:1"),
    ("RUSTDRIVE_BLOB__ALLOW_HTTP", "true"),
    ("RUSTDRIVE_BLOB__ACCESS_KEY_ID", "rustdrive"),
    ("RUSTDRIVE_BLOB__SECRET_ACCESS_KEY", "rustdrive-dev-secret"),
];

/// Checked after the phase-9 settings: its error proves they passed.
const LATER_ERROR: (&str, &str) = ("RUSTDRIVE_IDENTITY__RESOURCE_URL", "ftp://later");

fn rustdrive(args: &[&str], env: &[(&str, &str)], dir: &Path) -> Output {
    Command::new(BIN)
        .args(args)
        .current_dir(dir)
        .env_clear()
        .envs(STORAGE.iter().chain(env).copied())
        .output()
        .expect("run rustdrive")
}

/// The error a worker refuses to start with: stderr and stdout, which must never show a
/// connection string.
fn refused(env: &[(&str, &str)], dir: &Path) -> String {
    let out = rustdrive(&["serve", "--role", "worker"], env, dir);
    assert!(!out.status.success(), "the worker started");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(!text.contains("hunter2"), "a secret was printed: {text}");
    text
}

/// Writes a connection-string file holding the password `hunter2`.
fn url_file(dir: &Path, name: &str, url: &str) -> String {
    std::fs::write(dir.join(name), format!("{url}\n")).unwrap();
    name.to_owned()
}

/// Shards `s0` and `s1` from files, `s0` replicating with `replication`.
fn shards(dir: &Path, replication: &str) -> Vec<(&'static str, String)> {
    vec![
        (
            "RUSTDRIVE_DATABASE__SHARDS__S0__URL_FILE",
            url_file(dir, "s0", "postgres://rd:hunter2@127.0.0.1:1/s0"),
        ),
        (
            "RUSTDRIVE_DATABASE__SHARDS__S1__URL_FILE",
            url_file(dir, "s1", "postgres://rd:hunter2@127.0.0.1:1/s1"),
        ),
        (
            "RUSTDRIVE_DATABASE__SHARDS__S0__REPLICATION_URL_FILE",
            url_file(dir, "s0-replication", replication),
        ),
    ]
}

fn env_of<'a>(
    vars: &'a [(&'static str, String)],
    more: &[(&'a str, &'a str)],
) -> Vec<(&'a str, &'a str)> {
    vars.iter()
        .map(|(k, v)| (*k, v.as_str()))
        .chain(more.iter().copied())
        .collect()
}

const VERIFIED: &str =
    "postgres://rustdrive_replication:hunter2@127.0.0.1:1/s0?sslmode=verify-full";
const UNVERIFIED: &str = "postgres://rustdrive_replication:hunter2@127.0.0.1:1/s0?sslmode=require";

#[test]
fn defaults_and_a_verified_replication_connection_pass() {
    let dir = tempfile::tempdir().unwrap();
    let vars = shards(dir.path(), VERIFIED);
    let err = refused(&env_of(&vars, &[LATER_ERROR]), dir.path());
    assert!(err.contains("identity.resource_url"), "{err}");
}

#[test]
fn replication_connections_are_read_from_their_files() {
    let dir = tempfile::tempdir().unwrap();
    let vars = shards(dir.path(), VERIFIED);
    let admin = url_file(
        dir.path(),
        "s1-admin",
        "mysql://owner:hunter2@127.0.0.1:1/s1",
    );
    let env = [(
        "RUSTDRIVE_DATABASE__SHARDS__S1__MOVE_ADMIN_URL_FILE",
        admin.as_str(),
    )];
    // The file was read: its URL is checked, and named without its value.
    let err = refused(&env_of(&vars, &env), dir.path());
    assert!(
        err.contains("database.shards.s1.move_admin_url must be a postgres://"),
        "{err}"
    );

    let env = [(
        "RUSTDRIVE_DATABASE__SHARDS__S1__REPLICATION_URL_FILE",
        "no-such-file",
    )];
    let err = refused(&env_of(&vars, &env), dir.path());
    assert!(
        err.contains("cannot read database.shards.s1.replication_url_file"),
        "{err}"
    );
}

#[test]
fn an_unverified_replication_transport_is_refused_without_the_test_override() {
    let dir = tempfile::tempdir().unwrap();
    let vars = shards(dir.path(), UNVERIFIED);
    let err = refused(&env_of(&vars, &[LATER_ERROR]), dir.path());
    assert!(
        err.contains("database.shards.s0.replication_url must set sslmode=verify-full"),
        "{err}"
    );
    assert!(!err.contains("sslmode=require"), "{err}");

    let allow = ("RUSTDRIVE_MOVE__ONLINE__ALLOW_INSECURE_TRANSPORT", "true");
    let err = refused(&env_of(&vars, &[allow, LATER_ERROR]), dir.path());
    assert!(err.contains("identity.resource_url"), "{err}");
    assert!(
        err.contains("move.online.allow_insecure_transport is set"),
        "warned: {err}"
    );
}

#[test]
fn replication_connection_strings_are_refused_in_the_config_file() {
    let dir = tempfile::tempdir().unwrap();
    for field in ["replication_url", "move_admin_url"] {
        std::fs::write(
            dir.path().join("rustdrive.toml"),
            format!("[database.shards.s1]\n{field} = \"postgres://rd:hunter2@db1/rd\"\n"),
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
            err.contains(&format!("database.shards.s1.{field} holds a secret")),
            "{err}"
        );
        assert!(!err.contains("hunter2"), "{err}");
    }
}

#[test]
fn online_move_settings_are_bounded_and_unknown_keys_refused() {
    let dir = tempfile::tempdir().unwrap();
    let db = ("RUSTDRIVE_DATABASE__URL", "postgres://127.0.0.1:1/unused");
    for (key, value, named) in [
        (
            "RUSTDRIVE_MOVE__ONLINE__MAX_RETAINED_WAL_FRACTION",
            "0",
            "move.online.max_retained_wal_fraction",
        ),
        (
            "RUSTDRIVE_MOVE__ONLINE__MAX_RETAINED_WAL_FRACTION",
            "1.5",
            "move.online.max_retained_wal_fraction",
        ),
        (
            "RUSTDRIVE_MOVE__ONLINE__MAX_FENCE_ATTEMPTS",
            "0",
            "move.online.max_fence_attempts",
        ),
        (
            "RUSTDRIVE_MOVE__ONLINE__FENCE_LOCK_TIMEOUT_MS",
            "5000",
            "move.online.max_fence_seconds",
        ),
        (
            "RUSTDRIVE_MOVE__ONLINE__FENCE_MAX_LAG",
            "1",
            "fence_max_lag",
        ),
    ] {
        let err = refused(&[db, (key, value)], dir.path());
        assert!(err.contains(named), "{key}={value}: {err}");
    }
    let tuned = [
        db,
        ("RUSTDRIVE_MOVE__ONLINE__MAX_FENCE_SECONDS", "10"),
        ("RUSTDRIVE_MOVE__ONLINE__MAX_RETAINED_WAL_FRACTION", "0.25"),
        LATER_ERROR,
    ];
    let err = refused(&tuned, dir.path());
    assert!(err.contains("identity.resource_url"), "{err}");
}
