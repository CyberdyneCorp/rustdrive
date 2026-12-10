//! `rustdrive admin shard|tenant|catalog init|report` against real databases (phase 8, tasks
//! 2.5, 7.1 and 7.2):
//!
//! - `shard add` migrates an empty database, writes its identity and registers it; it refuses
//!   a database that is another shard's (naming that shard) or that already holds tenants.
//! - `catalog init` on a phase-7 database writes a placement for every tenant and a routing key
//!   for every share link, file request, access key and live site slug, back-fills residency,
//!   and a second run changes nothing.
//! - `report usage` with shard `s1` down lists `s0`'s tenants and names `s1` as failed.
//! - `audit verify` reads the chain on the shard the catalog places the tenant on.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role that may create databases) and `psql`; the
//! `catalog init` test also needs `RUSTDRIVE_CONFORMANCE_ENDPOINT` (an S3 store with the dev
//! credentials) for the node that creates its data. Skipped when unset, unless
//! `RUSTDRIVE_REQUIRE_DATABASE` or `RUSTDRIVE_REQUIRE_CONFORMANCE` is set.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use rustdrive_client::Client;
use rustdrive_client::types::PageQuery;
use rustdrive_client::types::drives::DriveKind;
use rustdrive_client::types::file_requests::CreateFileRequestRequest;
use rustdrive_client::types::files::{CreateFileRequest, CreateKind};
use rustdrive_client::types::links::{CreateLinkRequest, LinkRole};
use uuid::Uuid;

use support::issuer::TestIssuer;
use support::node::{Cluster, TestDatabase};

const BIN: &str = env!("CARGO_BIN_EXE_rustdrive");
/// A shard that is down: nothing listens there.
const DOWN: &str = "postgres://rustdrive:rustdrive@127.0.0.1:1/down";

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

/// `rustdrive` with the database settings in `env` and nothing else.
struct Rustdrive {
    env: Vec<(String, String)>,
}

impl Rustdrive {
    fn single(url: &str) -> Self {
        Self {
            env: vec![("RUSTDRIVE_DATABASE__URL".into(), url.into())],
        }
    }

    fn shards(shards: &[(&str, &str)]) -> Self {
        let env = shards
            .iter()
            .map(|(id, url)| {
                let key = format!("RUSTDRIVE_DATABASE__SHARDS__{}__URL", id.to_uppercase());
                (key, (*url).to_owned())
            })
            .collect();
        Self { env }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(BIN)
            .args(args)
            .env_clear()
            .env("RUSTDRIVE_LOG__LEVEL", "warn")
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .output()
            .expect("run rustdrive")
    }

    /// Stdout of a command that must succeed.
    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            out.status.success(),
            "{args:?}: {stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        stdout
    }

    /// Stdout and stderr of a command that must fail.
    fn fails(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(!out.status.success(), "{args:?} succeeded");
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    }
}

/// The unaligned, tuples-only result of `sql` on `url`.
fn psql(url: &str, sql: &str) -> String {
    let out = Command::new("psql")
        .args([url, "-XAtq", "-v", "ON_ERROR_STOP=1", "-c", sql])
        .output()
        .expect("psql is needed");
    assert!(
        out.status.success(),
        "{sql}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A tenant row (residency follows through migration 1105's trigger).
fn seed_tenant(url: &str, org: &str) -> Uuid {
    let id = Uuid::now_v7();
    let short = &id.simple().to_string()[20..];
    psql(
        url,
        &format!(
            "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id,
                 convergence_secret_wrapped, locator_secret_wrapped, object_secret_wrapped)
             VALUES ('{id}', '{org}', '{org}', '{short}', 'local', '\\x00', '\\x00', '\\x00')"
        ),
    );
    id
}

fn write_url(dir: &Path, name: &str, url: &str) -> String {
    let path = dir.join(name);
    std::fs::write(&path, format!("{url}\n")).unwrap();
    path.to_str().unwrap().to_owned()
}

fn add<'a>(id: &'a str, url_file: &'a str) -> [&'a str; 6] {
    ["admin", "shard", "add", id, "--url-file", url_file]
}

fn shard_migrations() -> usize {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../migrations");
    std::fs::read_dir(dir)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|x| x == "sql")
        })
        .count()
}

/// A migrated shard `s0` holding the catalog, after `catalog init`, and its installation ID.
fn initialized_s0(admin: &str) -> (TestDatabase, Rustdrive, String) {
    let s0 = TestDatabase::new(admin);
    let cli = Rustdrive::single(&s0.url);
    cli.ok(&["migrate"]);
    let init = cli.ok(&["admin", "catalog", "init"]);
    assert!(
        init.contains("shard s0: identity written, registered"),
        "{init}"
    );
    let installation = psql(
        &s0.url,
        "SELECT value FROM rustdrive_catalog.catalog_meta WHERE key = 'installation_id'",
    );
    (s0, cli, installation)
}

/// Every shard ID the catalog registers.
fn registered(s0: &TestDatabase) -> String {
    psql(
        &s0.url,
        "SELECT string_agg(id, ',' ORDER BY id) FROM rustdrive_catalog.shards",
    )
}

#[test]
fn shard_add_migrates_an_empty_database_and_writes_its_identity() {
    let Some(admin) = database() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let empty = TestDatabase::new(&admin);
    let empty_file = write_url(dir.path(), "empty", &empty.url);
    let uninitialized = TestDatabase::new(&admin);
    let before = Rustdrive::single(&uninitialized.url).fails(&add("s1", &empty_file));
    assert!(before.contains("catalog init"), "{before}");

    let (s0, cli, installation) = initialized_s0(&admin);
    let added = cli.ok(&add("s1", &empty_file));
    assert!(added.contains("identity written, registered"), "{added}");
    let applied = "SELECT count(*) FROM _sqlx_migrations WHERE success";
    assert_eq!(psql(&empty.url, applied), shard_migrations().to_string());
    let identity = "SELECT shard_id || ' ' || installation_id FROM rustdrive_shard_identity()";
    assert_eq!(psql(&empty.url, identity), format!("s1 {installation}"));
    assert_eq!(registered(&s0), "s0,s1");
    // Again: nothing to do.
    let again = cli.ok(&add("s1", &empty_file));
    assert!(again.contains("0 migrations applied"), "{again}");
    assert!(again.contains("already registered"), "{again}");
}

#[test]
fn shard_add_refuses_another_shards_database_and_one_holding_tenants() {
    let Some(admin) = database() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let (s0, cli, _) = initialized_s0(&admin);
    let empty = TestDatabase::new(&admin);
    let empty_file = write_url(dir.path(), "empty", &empty.url);
    cli.ok(&add("s1", &empty_file));

    // Another shard's database is refused, naming the shard it belongs to.
    let refused = cli.fails(&add("s2", &empty_file));
    assert!(refused.contains("this database is shard s1"), "{refused}");
    let s0_file = write_url(dir.path(), "s0", &s0.url);
    let refused = cli.fails(&add("s3", &s0_file));
    assert!(refused.contains("this database is shard s0"), "{refused}");
    // So is a database that already holds tenants, and a registered ID on a new database.
    let full = TestDatabase::new(&admin);
    Rustdrive::single(&full.url).ok(&["migrate"]);
    seed_tenant(&full.url, "org-full");
    let full_file = write_url(dir.path(), "full", &full.url);
    let refused = cli.fails(&add("s4", &full_file));
    assert!(refused.contains("holds 1 tenants"), "{refused}");
    let other = TestDatabase::new(&admin);
    let other_file = write_url(dir.path(), "other", &other.url);
    let refused = cli.fails(&add("s1", &other_file));
    assert!(
        refused.contains("registered with another database"),
        "{refused}"
    );
    assert_eq!(registered(&s0), "s0,s1", "nothing else registered");
}

#[test]
fn shards_are_weighted_drained_and_organizations_pre_placed() {
    let Some(admin) = database() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let (_s0, cli, _) = initialized_s0(&admin);
    let empty = TestDatabase::new(&admin);
    cli.ok(&add("s1", &write_url(dir.path(), "empty", &empty.url)));

    cli.ok(&["admin", "shard", "set", "s1", "--weight", "3"]);
    let drained = cli.ok(&["admin", "shard", "drain", "s1"]);
    assert!(
        drained.contains("draining, does not accept new tenants, weight 3"),
        "{drained}"
    );
    let list = cli.ok(&["admin", "shard", "list"]);
    let s1 = list.lines().find(|l| l.starts_with("s1 ")).unwrap();
    let columns: Vec<&str> = s1.split_whitespace().collect();
    assert_eq!(columns, ["s1", "draining", "no", "3", "0"], "{list}");
    let unknown = cli.fails(&["admin", "shard", "set", "s9", "--weight", "2"]);
    assert!(unknown.contains("no shard s9"), "{unknown}");

    // Pre-placement goes to an active shard only, once.
    let place = |shard: &'static str| {
        [
            "admin", "tenant", "place", "--org", "acme", "--shard", shard,
        ]
    };
    assert!(cli.fails(&place("s1")).contains("shard s1 is draining"));
    let placed = cli.ok(&place("s0"));
    assert!(
        placed.contains("acme") && placed.contains("provisioning"),
        "{placed}"
    );
    assert!(cli.fails(&place("s1")).contains("already placed on s0"));
    assert!(cli.ok(&["admin", "tenant", "list"]).contains("acme"));
    let show = cli.ok(&["admin", "tenant", "show", "--org", "acme"]);
    assert!(show.contains("shard        s0"), "{show}");
    assert!(show.contains("moves        none"), "{show}");
}

#[test]
fn report_usage_with_a_shard_down_lists_the_other_shards_tenants() {
    let Some(admin) = database() else {
        return;
    };
    let s0 = TestDatabase::new(&admin);
    Rustdrive::single(&s0.url).ok(&["migrate"]);
    seed_tenant(&s0.url, "org-a");
    seed_tenant(&s0.url, "org-b");

    let cli = Rustdrive::shards(&[("s0", &s0.url), ("s1", DOWN)]);
    let started = Instant::now();
    let out = cli.run(&["admin", "report", "usage"]);
    assert!(!out.status.success(), "a partial report exits non-zero");
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "bounded by the shard timeout"
    );
    let lines: Vec<serde_json::Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let s0_line = lines
        .iter()
        .find(|l| l["shard"] == "s0")
        .expect("s0 answered");
    let orgs: Vec<&str> = s0_line["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["org"].as_str().unwrap())
        .collect();
    assert_eq!(orgs, ["org-a", "org-b"]);
    let s1_line = lines
        .iter()
        .find(|l| l["shard"] == "s1")
        .expect("s1 reported");
    assert!(s1_line["error"].is_string(), "{s1_line}");
    assert!(
        !s1_line["error"]
            .as_str()
            .unwrap()
            .contains("rustdrive:rustdrive")
    );
    let summary = lines.last().unwrap();
    assert_eq!(summary["shards_failed"], serde_json::json!(["s1"]));
    assert_eq!(summary["shards_answered"], serde_json::json!(["s0"]));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("shards s1 did not answer"), "{stderr}");

    // Every shard up: the other reports answer whole.
    let cli = Rustdrive::single(&s0.url);
    for report in ["jobs", "audit"] {
        let out = cli.ok(&["admin", "report", report]);
        let summary: serde_json::Value = serde_json::from_str(out.lines().last().unwrap()).unwrap();
        assert_eq!(summary["shards_failed"], serde_json::json!([]), "{out}");
    }

    // A crossed configuration: the database configured as s1 is s0. Its outcome fails rather
    // than reporting s0's tenants under s1's name.
    cli.ok(&["admin", "catalog", "init"]);
    let crossed = Rustdrive::shards(&[("s0", &s0.url), ("s1", &s0.url)]);
    let out = crossed.run(&["admin", "report", "usage"]);
    assert!(!out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let s1_line: serde_json::Value = stdout
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .find(|l| l["shard"] == "s1")
        .expect("s1 reported");
    let error = s1_line["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("the database configured as shard s1 is shard s0"),
        "{s1_line}"
    );
}

/// Regression: with several shards, `audit verify` read the first shard only, so a tenant on
/// `s1` was "no tenant" and the chaos run's audit check skipped it.
#[test]
fn audit_verify_reads_the_shard_the_catalog_places_the_tenant_on() {
    let Some(admin) = database() else {
        return;
    };
    let (s0, s1) = (TestDatabase::new(&admin), TestDatabase::new(&admin));
    let cli = Rustdrive::shards(&[("s0", &s0.url), ("s1", &s1.url)]);
    cli.ok(&["migrate"]);
    seed_tenant(&s0.url, "org-a");
    seed_tenant(&s1.url, "org-b");
    cli.ok(&["admin", "catalog", "init"]);

    for org in ["org-a", "org-b"] {
        let out = cli.ok(&["admin", "audit", "verify", "--tenant", org]);
        assert!(
            out.starts_with(&format!("audit chain of tenant {org}: OK\n")),
            "{out}"
        );
    }
    let unknown = cli.fails(&["admin", "audit", "verify", "--tenant", "org-c"]);
    assert!(
        unknown.contains("no tenant for organization `org-c`"),
        "{unknown}"
    );

    // A placement on a shard this configuration does not name.
    let s0_only = Rustdrive::shards(&[("s0", &s0.url), ("s2", &s0.url)]);
    let out = s0_only.fails(&["admin", "audit", "verify", "--tenant", "org-b"]);
    assert!(
        out.contains("placed on shard s1, which is not configured"),
        "{out}"
    );
}

async fn personal_root(client: &Client) -> Uuid {
    let drives = client.list_drives(&PageQuery::default()).await.unwrap();
    let personal = drives.drives.iter().find(|d| d.kind == DriveKind::Personal);
    personal.expect("a personal drive").root_id
}

async fn folder(client: &Client, name: &str) -> Uuid {
    let request = CreateFileRequest {
        name: name.into(),
        parent_id: personal_root(client).await,
        kind: CreateKind::Folder,
        shortcut_target_id: None,
        description: None,
    };
    client.create_file(&request, None).await.unwrap().id
}

/// Every routing key the shard's tables hold, as `kind key tenant` lines.
const SHARD_KEYS: &str = "SELECT string_agg(k, E'\\n' ORDER BY k) FROM (
    SELECT 'share_link ' || encode(token_hash, 'hex') || ' ' || tenant_id AS k FROM share_links
    UNION ALL SELECT 'file_request ' || encode(token_hash, 'hex') || ' ' || tenant_id FROM file_requests
    UNION ALL SELECT 'access_key ' || key_id || ' ' || tenant_id FROM access_keys
    UNION ALL SELECT 'site_slug ' || slug || ' ' || tenant_id FROM sites) keys";
const CATALOG_KEYS: &str = "SELECT string_agg(kind || ' ' || key || ' ' || tenant_id, E'\\n'
    ORDER BY kind || ' ' || key || ' ' || tenant_id) FROM rustdrive_catalog.routing_keys";

/// What a phase-7 installation holds: two tenants, a share link, a file request (made through
/// a node), an app password and a live site; one tenant's residency row is lost.
async fn seed_phase_7_data(cluster: &Cluster, issuer: &TestIssuer) {
    let url = cluster.database_url().to_owned();
    {
        // A phase-7 node creates the data: two tenants, a share link and a file request.
        let node = cluster.start("api").await;
        let lifetime = Duration::from_secs(600);
        let client = |org: &str| {
            let token = issuer.admin_token("root", org, lifetime);
            Client::new(&node.url()).unwrap().with_token(token)
        };
        let (alpha, beta) = (client("org-alpha"), client("org-beta"));
        let docs = folder(&alpha, "docs").await;
        let link = CreateLinkRequest {
            role: LinkRole::View,
            expires_at: None,
            password: None,
            max_downloads: None,
        };
        alpha.create_link(docs, &link).await.unwrap();
        let request = CreateFileRequestRequest {
            title: "inbox".into(),
            ..CreateFileRequestRequest::default()
        };
        alpha.create_file_request(docs, &request).await.unwrap();
        personal_root(&beta).await;
    }
    let tenant = |org: &str| {
        psql(
            &url,
            &format!("SELECT id FROM tenants WHERE org_id = '{org}'"),
        )
    };
    let (alpha, beta) = (tenant("org-alpha"), tenant("org-beta"));
    // An app password of alpha's and a live site of beta's.
    psql(
        &url,
        &format!(
            "INSERT INTO access_keys (key_id, tenant_id, subject_id, kind, label, password_hash)
             VALUES ('RDK{}', '{alpha}', 'root', 'webdav', 'laptop', 'x')",
            "A".repeat(17)
        ),
    );
    psql(
        &url,
        &format!(
            "INSERT INTO sites (tenant_id, id, folder_id, slug, target, state, published_by)
             VALUES ('{beta}', '{}', '{}', 'beta-docs', 'rustdrive', 'published', 'root')",
            Uuid::now_v7(),
            Uuid::now_v7()
        ),
    );
    // Residency rows lost since 1105's back-fill are recorded again.
    psql(
        &url,
        &format!("DELETE FROM tenant_residency WHERE tenant_id = '{beta}'"),
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn catalog_init_places_every_tenant_and_routes_every_key_of_a_phase_7_database() {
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
    let cluster = Cluster::new(TestDatabase::new(&admin), &s3, &issuer.url, dir.path()).await;
    let url = cluster.database_url().to_owned();
    seed_phase_7_data(&cluster, &issuer).await;

    let init = cluster.run(&["admin", "catalog", "init"]);
    let stdout = String::from_utf8_lossy(&init.stdout);
    assert!(
        init.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&init.stderr)
    );
    assert!(stdout.contains("1 residency rows back-filled"), "{stdout}");
    assert!(
        stdout.contains("placements: 2 of 2 written; routing keys: 4 of 4 written"),
        "{stdout}"
    );

    let placed = psql(
        &url,
        "SELECT count(*) FROM rustdrive_catalog.tenant_placements p
         JOIN tenants t ON t.id = p.tenant_id AND t.org_id = p.org_id AND t.short_id = p.short_id
         WHERE p.shard_id = 's0' AND p.epoch = 1 AND p.state = 'active'",
    );
    assert_eq!(
        placed, "2",
        "one placement per tenant, as the shard records it"
    );
    assert_eq!(psql(&url, SHARD_KEYS), psql(&url, CATALOG_KEYS));
    assert_eq!(psql(&url, CATALOG_KEYS).lines().count(), 4);
    assert_eq!(
        psql(
            &url,
            "SELECT count(*) FROM tenant_residency WHERE state = 'active'"
        ),
        "2"
    );

    // A second run changes nothing, and the catalog matches the shards.
    let again = cluster.run(&["admin", "catalog", "init"]);
    let stdout = String::from_utf8_lossy(&again.stdout);
    assert!(again.status.success(), "{stdout}");
    assert!(
        stdout.contains("placements: 0 of 2 written; routing keys: 0 of 4 written, 0 removed"),
        "{stdout}"
    );
    let reconcile = cluster.run(&["admin", "catalog", "reconcile"]);
    let stdout = String::from_utf8_lossy(&reconcile.stdout);
    assert!(reconcile.status.success(), "{stdout}");
    assert!(
        stdout.contains("the catalog matches the shards"),
        "{stdout}"
    );
}
