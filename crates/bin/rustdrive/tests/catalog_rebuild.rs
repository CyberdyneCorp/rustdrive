//! The catalog-rebuild procedure of `docs/ops/sharding/backups.md` (phase 8, tasks 2.5 and 7.4):
//!
//! - A catalog restored from a backup older than a tenant's move is rebuilt from the shards:
//!   the tenant's placement points at `s1` again at its new epoch, its share link's routing key
//!   leads to it, `s1`'s gate admits it at that epoch while `s0`'s refuses it, and the link opens
//!   on a node serving `s1`.
//! - Two shards claiming one tenant are reported; the tenant keeps its placement at an epoch
//!   neither shard holds, so both gates refuse it, and once one copy is departed a rebuild
//!   places it again.
//!
//! The move is staged the way the mover leaves it (phase 8 W2-MOVE-CORE): the tenant's rows
//! copied to `s1` (here the whole database, as a template copy), `s1` `active` at epoch 2,
//! `s0` `departed`, the catalog pointing at `s1`. The backup and restore of the catalog are the
//! logical equivalent of the documented `pg_dump --schema=rustdrive_catalog` and restore: the
//! catalog's tables are copied aside before the move and copied back after it, so the test
//! does not depend on the client tools matching the server's version.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a superuser, which may create databases from a template)
//! and `psql`; the first test also needs `RUSTDRIVE_CONFORMANCE_ENDPOINT` (an S3 store with the
//! dev credentials). Skipped when unset, unless `RUSTDRIVE_REQUIRE_DATABASE` or
//! `RUSTDRIVE_REQUIRE_CONFORMANCE` is set.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::net::TcpListener;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use rustdrive_client::Client;
use rustdrive_client::types::PageQuery;
use rustdrive_client::types::drives::DriveKind;
use rustdrive_client::types::files::{CreateFileRequest, CreateKind};
use rustdrive_client::types::links::{CreateLinkRequest, LinkRole, PublicShareQuery};
use uuid::Uuid;

use support::issuer::TestIssuer;
use support::node::{Cluster, TestDatabase, fresh_database};

const BIN: &str = env!("CARGO_BIN_EXE_rustdrive");
/// The catalog's tables, in foreign-key order.
const CATALOG_TABLES: [&str; 5] = [
    "catalog_meta",
    "shards",
    "tenant_placements",
    "routing_keys",
    "tenant_moves",
];

fn require(names: &[&str], missing: &str) {
    let required: Vec<&&str> = names
        .iter()
        .filter(|n| std::env::var_os(n).is_some())
        .collect();
    assert!(required.is_empty(), "{required:?} set but {missing} is not");
    eprintln!("skipping: {missing} unset");
}

fn database() -> Option<String> {
    let url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok();
    if url.is_none() {
        require(
            &["RUSTDRIVE_REQUIRE_DATABASE"],
            "RUSTDRIVE_TEST_DATABASE_URL",
        );
    }
    url
}

/// The unaligned, tuples-only result of `sql` on `url`, or psql's error output.
fn try_psql(url: &str, sql: &str) -> Result<String, String> {
    let out = Command::new("psql")
        .args([url, "-XAtq", "-v", "ON_ERROR_STOP=1", "-c", sql])
        .output()
        .expect("psql is needed");
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).into_owned())
    }
}

fn psql(url: &str, sql: &str) -> String {
    try_psql(url, sql).unwrap_or_else(|err| panic!("{sql}: {err}"))
}

/// What the shard's gate answers for `tenant` at `epoch`: `active`, `fenced`, or the error.
fn gate(url: &str, tenant: &str, epoch: i64) -> String {
    let sql = format!("BEGIN; SELECT rustdrive_enter_tenant('{tenant}', {epoch}); COMMIT;");
    try_psql(url, &sql).unwrap_or_else(|err| err)
}

fn placement(catalog: &str, tenant: &str) -> String {
    psql(
        catalog,
        &format!(
            "SELECT shard_id || ' ' || epoch || ' ' || state
             FROM rustdrive_catalog.tenant_placements WHERE tenant_id = '{tenant}'"
        ),
    )
}

/// Copies the catalog's tables aside (the backup).
fn back_up_catalog(url: &str) {
    let copies: Vec<String> = CATALOG_TABLES
        .iter()
        .map(|t| format!("CREATE TABLE catalog_backup.{t} AS TABLE rustdrive_catalog.{t};"))
        .collect();
    psql(
        url,
        &format!("CREATE SCHEMA catalog_backup; {}", copies.join(" ")),
    );
}

/// Replaces the catalog's rows with the backup's (the restore).
fn restore_catalog(url: &str) {
    let tables: Vec<String> = CATALOG_TABLES
        .iter()
        .map(|t| format!("rustdrive_catalog.{t}"))
        .collect();
    let copies: Vec<String> = CATALOG_TABLES
        .iter()
        .map(|t| format!("INSERT INTO rustdrive_catalog.{t} SELECT * FROM catalog_backup.{t};"))
        .collect();
    let (tables, copies) = (tables.join(", "), copies.join(" "));
    psql(url, &format!("BEGIN; TRUNCATE {tables}; {copies} COMMIT;"));
}

/// A copy of a database (`CREATE DATABASE … TEMPLATE`), dropped with this value.
struct CopiedDatabase {
    admin_url: String,
    url: String,
}

impl CopiedDatabase {
    /// `source` must have no open connection.
    fn of(admin_url: &str, source: &str) -> Self {
        let url = fresh_database(admin_url);
        let name = |url: &str| url.rsplit_once('/').unwrap().1.to_owned();
        let (copy, source) = (name(&url), name(source));
        psql(admin_url, &format!("DROP DATABASE {copy}"));
        // The source's last connections (a stopped node's) may take a moment to close.
        let create = format!("CREATE DATABASE {copy} TEMPLATE {source}");
        let deadline = Instant::now() + Duration::from_secs(10);
        while let Err(err) = try_psql(admin_url, &create) {
            assert!(Instant::now() < deadline, "{create}: {err}");
            std::thread::sleep(Duration::from_millis(200));
        }
        Self {
            admin_url: admin_url.to_owned(),
            url,
        }
    }
}

impl Drop for CopiedDatabase {
    fn drop(&mut self) {
        let name = self.url.rsplit_once('/').unwrap().1;
        let _ = try_psql(
            &self.admin_url,
            &format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"),
        );
    }
}

/// `rustdrive` with only `env`.
fn rustdrive(env: &[(String, String)], args: &[&str]) -> Output {
    Command::new(BIN)
        .args(args)
        .env_clear()
        .env("RUSTDRIVE_LOG__LEVEL", "warn")
        .envs(env.iter().map(|(k, v)| (k, v)))
        .output()
        .expect("run rustdrive")
}

fn shard_env(shards: &[(&str, &str)]) -> Vec<(String, String)> {
    shards
        .iter()
        .map(|(id, url)| {
            let key = format!("RUSTDRIVE_DATABASE__SHARDS__{}__URL", id.to_uppercase());
            (key, (*url).to_owned())
        })
        .collect()
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

async fn personal_root(client: &Client) -> Uuid {
    let drives = client.list_drives(&PageQuery::default()).await.unwrap();
    let personal = drives.drives.iter().find(|d| d.kind == DriveKind::Personal);
    personal.expect("a personal drive").root_id
}

/// A shared folder of `client`'s and its share link's token.
async fn shared_folder(client: &Client) -> String {
    let request = CreateFileRequest {
        name: "handbook".into(),
        parent_id: personal_root(client).await,
        kind: CreateKind::Folder,
        shortcut_target_id: None,
        description: None,
    };
    let folder = client.create_file(&request, None).await.unwrap().id;
    let link = CreateLinkRequest {
        role: LinkRole::View,
        expires_at: None,
        password: None,
        max_downloads: None,
    };
    client.create_link(folder, &link).await.unwrap().token
}

#[tokio::test(flavor = "multi_thread")]
async fn a_catalog_restored_from_before_a_move_is_rebuilt_and_the_share_link_opens() {
    let Some(admin) = database() else {
        return;
    };
    let Ok(s3) = std::env::var("RUSTDRIVE_CONFORMANCE_ENDPOINT") else {
        require(
            &["RUSTDRIVE_REQUIRE_CONFORMANCE"],
            "RUSTDRIVE_CONFORMANCE_ENDPOINT",
        );
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
    let mut cluster = Cluster::new(TestDatabase::new(&admin), &s3, &issuer.url, dir.path()).await;
    let s0 = cluster.database_url().to_owned();
    let lifetime = Duration::from_secs(600);
    let token = {
        let node = cluster.start("api").await;
        let client = |org: &str| {
            let token = issuer.admin_token("root", org, lifetime);
            Client::new(&node.url()).unwrap().with_token(token)
        };
        personal_root(&client("org-stays")).await;
        shared_folder(&client("org-moves")).await
    };
    let tenant = |org: &str| {
        psql(
            &s0,
            &format!("SELECT id FROM tenants WHERE org_id = '{org}'"),
        )
    };
    let (moves, stays) = (tenant("org-moves"), tenant("org-stays"));
    let out = cluster.run(&["admin", "catalog", "init"]);
    assert!(out.status.success(), "{}", text(&out));

    // The catalog backup, taken before the move.
    back_up_catalog(&s0);

    // The move, as the mover leaves it: the rows on s1, s1 active at epoch 2, s0 departed, the
    // catalog pointing at s1.
    let s1 = CopiedDatabase::of(&admin, &s0);
    psql(
        &s1.url,
        &format!(
            "DROP SCHEMA rustdrive_catalog CASCADE; DROP SCHEMA catalog_backup CASCADE;
             UPDATE schema_meta SET value = 's1' WHERE key = 'shard_id';
             UPDATE tenant_residency SET state = 'active', epoch = 2 WHERE tenant_id = '{moves}';
             DELETE FROM tenant_residency WHERE tenant_id = '{stays}';"
        ),
    );
    psql(
        &s0,
        &format!(
            "UPDATE tenant_residency SET state = 'departed' WHERE tenant_id = '{moves}';
             INSERT INTO rustdrive_catalog.shards (id) VALUES ('s1');
             UPDATE rustdrive_catalog.tenant_placements SET shard_id = 's1', epoch = 2
             WHERE tenant_id = '{moves}';"
        ),
    );

    // The catalog is lost and restored from the backup: the tenant is back on s0.
    restore_catalog(&s0);
    assert_eq!(placement(&s0, &moves), "s0 1 active");

    // The rebuild, with both shards configured.
    let shards = shard_env(&[("s0", &s0), ("s1", &s1.url)]);
    let out = rustdrive(&shards, &["admin", "catalog", "rebuild"]);
    let report = text(&out);
    assert!(out.status.success(), "{report}");
    assert!(report.contains("shard s1: registered again"), "{report}");
    assert_eq!(placement(&s0, &moves), "s1 2 active");
    assert_eq!(placement(&s0, &stays), "s0 1 active");
    let route = psql(
        &s0,
        "SELECT tenant_id FROM rustdrive_catalog.routing_keys WHERE kind = 'share_link'",
    );
    assert_eq!(route, moves, "the share link leads to the moved tenant");
    assert_eq!(gate(&s1.url, &moves, 2), "active");
    assert!(gate(&s0, &moves, 2).contains("tenant_not_here"));
    let reconcile = rustdrive(&shards, &["admin", "catalog", "reconcile"]);
    assert!(reconcile.status.success(), "{}", text(&reconcile));

    // The share link opens on a node serving s1.
    cluster.unset("RUSTDRIVE_DATABASE__URL");
    cluster.set("RUSTDRIVE_DATABASE__SHARDS__S1__URL", &s1.url);
    let node = cluster.start("api").await;
    let anonymous = Client::new(&node.url()).unwrap();
    let opened = anonymous
        .open_link(&token, None, &PublicShareQuery::default())
        .await
        .unwrap();
    assert_eq!(opened.node.name, "handbook");
}

/// A tenant row (residency follows through migration 1105's trigger).
fn seed_tenant(url: &str, id: &str, org: &str) {
    let short = &id.replace('-', "")[20..];
    psql(
        url,
        &format!(
            "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id,
                 convergence_secret_wrapped, locator_secret_wrapped, object_secret_wrapped)
             VALUES ('{id}', '{org}', '{org}', '{short}', 'local', '\\x00', '\\x00', '\\x00')"
        ),
    );
}

/// The report of a command that must succeed.
fn succeeds(env: &[(String, String)], args: &[&str]) -> String {
    let out = rustdrive(env, args);
    assert!(out.status.success(), "{args:?}: {}", text(&out));
    text(&out)
}

/// The report of a command that must fail.
fn fails(env: &[(String, String)], args: &[&str]) -> String {
    let out = rustdrive(env, args);
    assert!(!out.status.success(), "{args:?} succeeded: {}", text(&out));
    text(&out)
}

#[test]
fn two_shards_claiming_one_tenant_are_reported_and_the_tenant_is_left_unavailable() {
    let Some(admin) = database() else {
        return;
    };
    let (s0, s1) = (TestDatabase::new(&admin), TestDatabase::new(&admin));
    for url in [&s0.url, &s1.url] {
        // One database at a time: this build's `migrate` applies only the first shard of the
        // shard form (W2-RUNTIME migrates them all).
        succeeds(
            &[("RUSTDRIVE_DATABASE__URL".to_owned(), url.clone())],
            &["migrate"],
        );
    }
    let env = shard_env(&[("s0", &s0.url), ("s1", &s1.url)]);
    let (rebuild, reconcile) = (
        ["admin", "catalog", "rebuild"],
        ["admin", "catalog", "reconcile"],
    );
    let (twice, once) = (Uuid::now_v7().to_string(), Uuid::now_v7().to_string());
    seed_tenant(&s0.url, &twice, "org-twice");
    seed_tenant(&s1.url, &once, "org-once");
    succeeds(&env, &["admin", "catalog", "init"]);
    assert_eq!(placement(&s0.url, &twice), "s0 1 active");
    assert_eq!(placement(&s0.url, &once), "s1 1 active");

    // A restore gone wrong: s1 holds the tenant too, active.
    seed_tenant(&s1.url, &twice, "org-twice");
    let report = fails(&env, &rebuild);
    let conflict = format!(
        "conflict: tenant {twice} (org org-twice) is claimed by shards s0, s1; left \
         unavailable at epoch 2"
    );
    assert!(report.contains(&conflict), "{report}");
    assert_eq!(
        placement(&s0.url, &twice),
        "s0 2 active",
        "kept, not guessed"
    );
    let gates = [gate(&s0.url, &twice, 2), gate(&s1.url, &twice, 2)];
    assert!(
        gates.iter().all(|g| g.contains("tenant_not_here")),
        "{gates:?}"
    );
    assert_eq!(
        placement(&s0.url, &once),
        "s1 1 active",
        "other tenants are rebuilt"
    );
    assert_eq!(gate(&s1.url, &once, 1), "active");
    assert!(fails(&env, &reconcile).contains(&conflict));
    assert!(fails(&env, &rebuild).contains(&conflict));
    assert_eq!(
        placement(&s0.url, &twice),
        "s0 2 active",
        "the epoch does not creep"
    );

    // The operator departs one copy; the rebuild places the tenant again.
    psql(
        &s1.url,
        &format!("UPDATE tenant_residency SET state = 'departed' WHERE tenant_id = '{twice}'"),
    );
    succeeds(&env, &rebuild);
    assert_eq!(placement(&s0.url, &twice), "s0 1 active");
    assert_eq!(gate(&s0.url, &twice, 1), "active");

    // A shard configured with another shard's database is refused before anything is written.
    let crossed = shard_env(&[("s0", &s0.url), ("s1", &s0.url)]);
    let report = fails(&crossed, &rebuild);
    assert!(
        report.contains("the database configured as shard s1 is shard s0"),
        "{report}"
    );
}
