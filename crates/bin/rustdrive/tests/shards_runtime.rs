//! One runtime per shard in the served binary (phase 8, W2-RUNTIME, tasks 4.1 to 4.5;
//! `docs/ops/sharding/runtime.md`).
//!
//! Two databases on the test server are shards `s0` and `s1`; the catalog lives in `s0`'s
//! database (schema `rustdrive_catalog`). Tenants are provisioned by single-shard nodes on each
//! database, then `rustdrive admin catalog init` writes each shard's identity, registers both
//! and places each tenant on the shard that holds it, as an operator upgrading would.
//!
//! - A shard URL that points at another shard's database (task 3.2, T13): the node reports
//!   `shard:s1` degraded, logs both identities, never routes a tenant of `s1` there, and serves
//!   it once the URL is right. A single-database node whose catalog is down at startup still
//!   refuses a database that claims another shard. PostgreSQL only: the nodes have no object
//!   store.
//! - `rustdrive migrate` reports the catalog and each shard, and applies nothing the second time.
//! - Workers elect one holder per singleton per shard, in each shard's own `pg_locks`; killing
//!   the holder of `s0`'s `trash.purge` moves only `s0`'s lock, within 30 s.
//! - A shard whose database is unreachable does not stop the other shard's runtime.
//! - A shard behind the schema keeps `/readyz` at 200 naming `shard:s1` as degraded, while only
//!   its tenants get 503 `shard_unavailable`; an unreachable catalog makes `/readyz` 503 naming
//!   `catalog`.
//! - A tenant's change stream ends when the catalog moves the tenant to another shard.
//! - Over a live Pyloros, a grant removed on one node for a tenant on `s1` is refused by another
//!   node within 2 s (`tests/pyloros/rebac_contract.py`, the Pyloros workflow).
//! - With a delayed replica on `s0` and none on `s1`, each shard's tenants read their own writes
//!   (`deploy/compose.replica.yaml`, the read-replica workflow).
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (Postgres whose role may create databases, and `psql`)
//! and, except for the identity tests, `RUSTDRIVE_CONFORMANCE_ENDPOINT` (an S3 store with the
//! dev credentials); skipped when either is unset. Each test drops its databases.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use rustdrive_client::Client;
use rustdrive_client::types::PageQuery;
use rustdrive_client::types::files::{CreateFileRequest, CreateKind, ListFilesQuery};
use rustdrive_client::types::sharing::{CreatePermissionRequest, ShareRole, Subject, SubjectType};
use serde_json::Value;
use support::issuer::TestIssuer;
use support::node::{Cluster, Node, TestDatabase};

/// The first key of every singleton advisory lock (`rustdrive_postgres::singleton`).
const SINGLETON_NAMESPACE: i64 = 0x5244_0001;

/// The second key of the lock named `name`, as `PgSingletonLock` derives it.
fn lock_key(name: &str) -> i64 {
    let hash = name.bytes().fold(0x811c_9dc5_u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    });
    i64::from(hash & 0x7fff_ffff)
}

/// Runs `sql` on `url` and returns its unaligned, tuples-only output.
fn psql(url: &str, sql: &str) -> String {
    let out = Command::new("psql")
        .arg(url)
        .args(["-At", "-v", "ON_ERROR_STOP=1", "-c", sql])
        .output()
        .expect("psql is needed");
    assert!(out.status.success(), "{sql}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// The backend PIDs holding singleton `name` in the database at `url`.
fn holders(url: &str, name: &str) -> Vec<i32> {
    let sql = format!(
        "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND granted AND objsubid = 2 \
         AND classid = {SINGLETON_NAMESPACE} AND objid = {} \
         AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
        lock_key(name)
    );
    psql(url, &sql)
        .lines()
        .map(|pid| pid.parse().unwrap())
        .collect()
}

/// Waits until `check` holds, for up to `within`.
async fn until(what: &str, within: Duration, mut check: impl FnMut() -> bool) {
    let start = Instant::now();
    while !check() {
        assert!(start.elapsed() < within, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn failing(body: &str) -> Vec<String> {
    let body: Value = serde_json::from_str(body).unwrap();
    serde_json::from_value(body["failing"].clone()).unwrap_or_default()
}

fn degraded(body: &str) -> Vec<String> {
    let body: Value = serde_json::from_str(body).unwrap();
    serde_json::from_value(body["degraded"].clone()).unwrap_or_default()
}

/// Two shard databases and the cluster settings to serve them.
struct Shards {
    /// The cluster, configured with `database.shards.s0` and `s1` (and no `database.url`).
    cluster: Cluster,
    issuer: Arc<TestIssuer>,
    s0: String,
    s1: String,
    /// Shard `s1`'s database, dropped after the cluster's nodes.
    _s1_db: TestDatabase,
}

const ORG_ZERO: &str = "org-zero";
const ORG_ONE: &str = "org-one";
/// The subject of the tests' tokens, unless a live Pyloros names real accounts.
const USER: &str = "user-1";

impl Shards {
    /// A migrated `s0` (with the catalog) and a fresh, unmigrated `s1`, configured as shards.
    async fn new(dir: &Path) -> Option<Self> {
        let (Ok(admin_url), Ok(s3)) = (
            std::env::var("RUSTDRIVE_TEST_DATABASE_URL"),
            std::env::var("RUSTDRIVE_CONFORMANCE_ENDPOINT"),
        ) else {
            eprintln!(
                "skipping: RUSTDRIVE_TEST_DATABASE_URL or RUSTDRIVE_CONFORMANCE_ENDPOINT unset"
            );
            return None;
        };
        Some(Self::on(&admin_url, &s3, dir).await)
    }

    /// The same, with both shard databases on the server at `admin_url`.
    async fn on(admin_url: &str, s3: &str, dir: &Path) -> Self {
        let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
        let s1_db = TestDatabase::new(admin_url);
        let mut cluster = Cluster::new(TestDatabase::new(admin_url), s3, &issuer.url, dir).await;
        let (s0, s1) = (cluster.database_url().to_owned(), s1_db.url.clone());
        cluster.unset("RUSTDRIVE_DATABASE__URL");
        cluster.set("RUSTDRIVE_DATABASE__SHARDS__S0__URL", &s0);
        cluster.set("RUSTDRIVE_DATABASE__SHARDS__S1__URL", &s1);
        cluster.set("RUSTDRIVE_SHUTDOWN__READINESS_GRACE_SECONDS", "0");
        Self {
            cluster,
            issuer,
            s0,
            s1,
            _s1_db: s1_db,
        }
    }

    /// Migrates both shards, provisions `org-zero` on `s0` and `org-one` on `s1` through
    /// single-shard nodes, and places both in the catalog.
    async fn with_tenants(dir: &Path) -> Option<Self> {
        let mut shards = Self::new(dir).await?;
        shards.place([ORG_ZERO, ORG_ONE], USER).await;
        Some(shards)
    }

    /// Migrates both shards, provisions `orgs[0]` on `s0` and `orgs[1]` on `s1` (as `subject`)
    /// through single-shard nodes, and places both in the catalog (`catalog init`).
    async fn place(&mut self, orgs: [&str; 2], subject: &str) {
        let migrate = self.cluster.run(&["migrate"]);
        assert!(migrate.status.success(), "{migrate:?}");
        for (url, org) in [(self.s0.clone(), orgs[0]), (self.s1.clone(), orgs[1])] {
            self.provision_alone(&url, org, subject).await;
        }
        self.init_catalog();
    }

    /// `rustdrive admin catalog init` over both shards: writes each shard's identity (which
    /// every node's shard pools check), registers both and places each shard's tenants on it.
    fn init_catalog(&self) {
        let init = self.cluster.run(&["admin", "catalog", "init"]);
        assert!(init.status.success(), "{init:?}");
    }

    /// Provisions `org` on the database at `url` with a node that serves it alone.
    async fn provision_alone(&mut self, url: &str, org: &str, subject: &str) {
        let cluster = &mut self.cluster;
        cluster.unset("RUSTDRIVE_DATABASE__SHARDS__S0__URL");
        cluster.unset("RUSTDRIVE_DATABASE__SHARDS__S1__URL");
        cluster.set("RUSTDRIVE_DATABASE__URL", url);
        // Alone, the database is also the node's catalog (in schema rustdrive_catalog), which
        // startup checks; `migrate` brings it to this binary's schema as an operator would.
        let migrate = cluster.run(&["migrate"]);
        assert!(migrate.status.success(), "{migrate:?}");
        let node = cluster.start("api").await;
        let token = self.token_of(subject, org);
        self.drives_as(&node, &token).await.expect("provisioned");
        drop(node);
        let cluster = &mut self.cluster;
        cluster.unset("RUSTDRIVE_DATABASE__URL");
        cluster.set("RUSTDRIVE_DATABASE__SHARDS__S0__URL", &self.s0);
        cluster.set("RUSTDRIVE_DATABASE__SHARDS__S1__URL", &self.s1);
    }

    fn token(&self, org: &str) -> String {
        self.token_of(USER, org)
    }

    fn token_of(&self, subject: &str, org: &str) -> String {
        self.issuer
            .member_token(subject, org, Duration::from_secs(600))
    }

    /// `GET /v1/drives` as a member of `org`: the number of drives, or the status and body.
    async fn drives(&self, node: &Node, org: &str) -> Result<usize, (u16, String)> {
        self.drives_as(node, &self.token(org)).await
    }

    async fn drives_as(&self, node: &Node, token: &str) -> Result<usize, (u16, String)> {
        list_drives(node, token).await
    }
}

/// `GET /v1/drives` with `token`: the number of drives, or the status and body.
async fn list_drives(node: &Node, token: &str) -> Result<usize, (u16, String)> {
    let response = reqwest::Client::new()
        .get(format!("{}/v1/drives", node.url()))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    let body = response.text().await.unwrap();
    if status != 200 {
        return Err((status, body));
    }
    let body: Value = serde_json::from_str(&body).unwrap();
    Ok(body["drives"].as_array().map_or(0, Vec::len))
}

/// Task 4.5: three results the first time, nothing applied the second.
#[tokio::test(flavor = "multi_thread")]
async fn migrate_reports_the_catalog_and_every_shard_and_applies_nothing_again() {
    let dir = tempfile::tempdir().unwrap();
    let Some(shards) = Shards::new(dir.path()).await else {
        return;
    };
    let first = shards.cluster.run(&["migrate"]);
    assert!(first.status.success(), "{first:?}");
    let report = String::from_utf8(first.stdout).unwrap();
    let lines: Vec<&str> = report.lines().collect();
    assert_eq!(lines.len(), 3, "{report}");
    assert_eq!(lines[0], "catalog: schema is current; nothing applied");
    assert_eq!(lines[1], "shard s0: schema is current; nothing applied");
    assert!(lines[2].starts_with("shard s1: applied ["), "{report}");

    let second = shards.cluster.run(&["migrate"]);
    assert!(second.status.success(), "{second:?}");
    let report = String::from_utf8(second.stdout).unwrap();
    assert_eq!(
        report.lines().collect::<Vec<_>>(),
        [
            "catalog: schema is current; nothing applied",
            "shard s0: schema is current; nothing applied",
            "shard s1: schema is current; nothing applied",
        ]
    );
}

/// Task 4.1: worker A serves `s0`, worker B serves both. Each shard has one holder of
/// `trash.purge`; killing A (the holder on `s0`) moves `s0`'s lock to B within 30 s and leaves
/// `s1`'s holder alone.
#[tokio::test(flavor = "multi_thread")]
async fn each_shard_elects_its_own_holders_and_a_killed_holder_moves_only_its_shard() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut shards) = Shards::new(dir.path()).await else {
        return;
    };
    let migrate = shards.cluster.run(&["migrate"]);
    assert!(migrate.status.success(), "{migrate:?}");
    shards.init_catalog();
    shards
        .cluster
        .set("RUSTDRIVE_JOBS__POLL_INTERVAL_MS", "200");
    let name = "trash.purge";

    let mut a = shards
        .cluster
        .spawn("worker", &[("RUSTDRIVE_WORKER__SHARDS", "[s0]".into())]);
    a.readiness(200, Duration::from_secs(30)).await;
    until("A to hold s0's lock", Duration::from_secs(30), || {
        holders(&shards.s0, name).len() == 1
    })
    .await;
    let a_on_s0 = holders(&shards.s0, name);
    assert!(holders(&shards.s1, name).is_empty(), "nobody serves s1 yet");

    let b = shards.cluster.spawn("worker", &[]);
    b.readiness(200, Duration::from_secs(30)).await;
    until("B to hold s1's lock", Duration::from_secs(30), || {
        holders(&shards.s1, name).len() == 1
    })
    .await;
    let b_on_s1 = holders(&shards.s1, name);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(holders(&shards.s0, name), a_on_s0, "A keeps s0's lock");

    a.kill();
    until("B to take s0's lock", Duration::from_secs(30), || {
        let now = holders(&shards.s0, name);
        now.len() == 1 && now != a_on_s0
    })
    .await;
    assert_eq!(
        holders(&shards.s1, name),
        b_on_s1,
        "s1's holder did not move"
    );
    drop(b);
}

/// Task 4.5: `s1` unreachable; the worker keeps running `s0`'s singletons.
#[tokio::test(flavor = "multi_thread")]
async fn a_shard_that_is_down_leaves_the_other_shards_runtime_ticking() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut shards) = Shards::new(dir.path()).await else {
        return;
    };
    let migrate = shards.cluster.run(&["migrate"]);
    assert!(migrate.status.success(), "{migrate:?}");
    shards.init_catalog();
    let dead = format!(
        "postgres://rustdrive:rustdrive@127.0.0.1:{}/none",
        support::node::free_port()
    );
    shards
        .cluster
        .set("RUSTDRIVE_DATABASE__SHARDS__S1__URL", &dead);
    let node = shards.cluster.spawn("worker", &[]);
    let body = node.readiness(200, Duration::from_secs(30)).await;
    assert_eq!(degraded(&body), ["shard:s1"], "{body}");
    until(
        "s0's singletons to be held",
        Duration::from_secs(30),
        || {
            holders(&shards.s0, "trash.purge").len() == 1
                && holders(&shards.s0, "audit.writer").len() == 1
        },
    )
    .await;
}

/// Task 4.5: `s1` behind the schema: the node stays ready naming `shard:s1`; `org-one` (on
/// `s1`) gets 503 `shard_unavailable` and `org-zero` (on `s0`) is served.
#[tokio::test(flavor = "multi_thread")]
async fn a_shard_behind_the_schema_fails_only_its_tenants() {
    let dir = tempfile::tempdir().unwrap();
    let Some(shards) = Shards::with_tenants(dir.path()).await else {
        return;
    };
    psql(
        &shards.s1,
        "DELETE FROM _sqlx_migrations WHERE version = (SELECT max(version) FROM _sqlx_migrations)",
    );
    let node = shards.cluster.start("api").await;
    let body = node.readiness(200, Duration::from_secs(30)).await;
    assert_eq!(degraded(&body), ["shard:s1"], "{body}");
    assert!(failing(&body).is_empty(), "{body}");

    assert_eq!(shards.drives(&node, ORG_ZERO).await, Ok(1));
    let (status, body) = shards.drives(&node, ORG_ONE).await.unwrap_err();
    assert_eq!(status, 503, "{body}");
    assert!(body.contains("shard_unavailable"), "{body}");
}

/// Task 4.5: an unreachable catalog makes the node unready, naming `catalog`.
#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_catalog_makes_the_node_unready() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut shards) = Shards::new(dir.path()).await else {
        return;
    };
    let migrate = shards.cluster.run(&["migrate"]);
    assert!(migrate.status.success(), "{migrate:?}");
    let dead = format!(
        "postgres://rustdrive:rustdrive@127.0.0.1:{}/none",
        support::node::free_port()
    );
    shards
        .cluster
        .set("RUSTDRIVE_DATABASE__CATALOG__URL", &dead);
    let node = shards.cluster.spawn("api", &[]);
    let body = node.readiness(503, Duration::from_secs(30)).await;
    assert!(failing(&body).contains(&"catalog".to_owned()), "{body}");
}

/// Task 3.2 (T13), PostgreSQL only: shard `s1`'s URL points at `s0`'s database. The node
/// stays ready on `s0` and reports `shard:s1` degraded, its log names both identities, and the
/// organization placed on `s1` gets 503 `shard_unavailable` with nothing created for it in
/// `s0`'s database; the one on `s0` is served. Pointed at its own database, `s1` serves it.
#[tokio::test(flavor = "multi_thread")]
async fn a_shard_url_pointing_at_another_shards_database_is_never_routed_to() {
    let Ok(admin) = std::env::var("RUSTDRIVE_TEST_DATABASE_URL") else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL unset");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
    let s1_db = TestDatabase::new(&admin);
    let mut cluster =
        Cluster::without_object_store(TestDatabase::new(&admin), &issuer.url, dir.path());
    let s0 = cluster.database_url().to_owned();
    // An installation of `s0` (its catalog) to which `s1` is added, as an operator would.
    let init = cluster.run(&["admin", "catalog", "init"]);
    assert!(init.status.success(), "{init:?}");
    let url_file = dir.path().join("s1.url");
    std::fs::write(&url_file, &s1_db.url).unwrap();
    let url_file = url_file.to_str().unwrap();
    let add = cluster.run(&["admin", "shard", "add", "s1", "--url-file", url_file]);
    assert!(add.status.success(), "{add:?}");
    for (org, shard) in [(ORG_ZERO, "s0"), (ORG_ONE, "s1")] {
        let place = cluster.run(&["admin", "tenant", "place", "--org", org, "--shard", shard]);
        assert!(place.status.success(), "{place:?}");
    }
    let installation = psql(
        &s0,
        "SELECT value FROM rustdrive_catalog.catalog_meta WHERE key = 'installation_id'",
    );
    cluster.unset("RUSTDRIVE_DATABASE__URL");
    cluster.set("RUSTDRIVE_DATABASE__SHARDS__S0__URL", &s0);
    cluster.set("RUSTDRIVE_DATABASE__SHARDS__S1__URL", &s0);
    let token = |org: &str| issuer.member_token(USER, org, Duration::from_secs(600));

    let log = dir.path().join("crossed.log");
    let node = cluster.spawn_logged("api", &[], &log);
    // Without an object store `blob_store` fails readiness, which says nothing about shards.
    let body = node.readiness(503, Duration::from_secs(30)).await;
    assert_eq!(failing(&body), ["blob_store"], "{body}");
    assert_eq!(degraded(&body), ["shard:s1"], "{body}");
    let (status, body) = list_drives(&node, &token(ORG_ONE)).await.unwrap_err();
    assert_eq!(status, 503, "{body}");
    assert!(body.contains("shard_unavailable"), "{body}");
    assert_eq!(list_drives(&node, &token(ORG_ZERO)).await, Ok(1));
    let created = format!("SELECT count(*) FROM tenants WHERE org_id = '{ORG_ONE}'");
    assert_eq!(
        psql(&s0, &created),
        "0",
        "nothing of s1's tenant in s0's database"
    );
    drop(node);
    let logged = std::fs::read_to_string(&log).unwrap();
    let mismatch = format!(
        "expected shard s1 of installation {installation}, found shard s0 of installation \
         {installation}"
    );
    assert!(logged.contains(&mismatch), "{logged}");

    cluster.set("RUSTDRIVE_DATABASE__SHARDS__S1__URL", &s1_db.url);
    let node = cluster.spawn("api", &[]);
    let body = node.readiness(503, Duration::from_secs(30)).await;
    assert!(degraded(&body).is_empty(), "{body}");
    assert_eq!(list_drives(&node, &token(ORG_ONE)).await, Ok(1));
    assert_eq!(psql(&s1_db.url, &created), "1");
    assert_eq!(psql(&s0, &created), "0");
}

/// Task 3.2 (T13), PostgreSQL only: a single-database node (`database.url`) whose catalog
/// (`database.catalog.url`) cannot be read at startup, and whose URL points at a database that
/// claims shard `s1`. The phase-7 upgrade path tolerates a database with no identity, never one
/// that is another shard's: `database` fails readiness, the log names both identities and the
/// node serves nothing from that database.
#[tokio::test(flavor = "multi_thread")]
async fn a_single_database_that_is_another_shards_is_refused_while_the_catalog_is_down() {
    let Ok(admin) = std::env::var("RUSTDRIVE_TEST_DATABASE_URL") else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL unset");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
    let mut cluster =
        Cluster::without_object_store(TestDatabase::new(&admin), &issuer.url, dir.path());
    let url = cluster.database_url().to_owned();
    let migrate = cluster.run(&["migrate"]);
    assert!(migrate.status.success(), "{migrate:?}");
    psql(
        &url,
        "SELECT rustdrive_claim_shard_identity('s1', gen_random_uuid())",
    );
    let dead = format!(
        "postgres://rustdrive:rustdrive@127.0.0.1:{}/none",
        support::node::free_port()
    );
    cluster.set("RUSTDRIVE_DATABASE__CATALOG__URL", &dead);

    let log = dir.path().join("single.log");
    let node = cluster.spawn_logged("api", &[], &log);
    let body = node.readiness(503, Duration::from_secs(30)).await;
    assert!(failing(&body).contains(&"database".to_owned()), "{body}");
    let token = issuer.member_token(USER, ORG_ZERO, Duration::from_secs(600));
    let (status, body) = list_drives(&node, &token).await.unwrap_err();
    assert_eq!(status, 503, "{body}");
    drop(node);
    let created = format!("SELECT count(*) FROM tenants WHERE org_id = '{ORG_ZERO}'");
    assert_eq!(psql(&url, &created), "0", "nothing written there");
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(
        logged.contains("expected shard s0 (or no identity), found shard s1"),
        "{logged}"
    );
}

/// Task 4.3: both tenants are served by one node, each on its shard, and a tenant's change
/// stream ends when the catalog moves it to the other shard.
#[tokio::test(flavor = "multi_thread")]
async fn each_tenant_is_served_on_its_shard_and_its_stream_ends_at_cut_over() {
    let dir = tempfile::tempdir().unwrap();
    let Some(shards) = Shards::with_tenants(dir.path()).await else {
        return;
    };
    let node = shards.cluster.start("api").await;
    assert_eq!(shards.drives(&node, ORG_ZERO).await, Ok(1));
    assert_eq!(shards.drives(&node, ORG_ONE).await, Ok(1));
    let client = Client::new(&node.url())
        .unwrap()
        .with_token(shards.token(ORG_ZERO));
    client.list_drives(&PageQuery::default()).await.unwrap();

    let response = reqwest::Client::new()
        .get(format!("{}/v1/changes/watch", node.url()))
        .bearer_auth(shards.token(ORG_ZERO))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let mut body = response.bytes_stream();
    // The stream is open: its first bytes (`retry:`) arrive.
    let first = tokio::time::timeout(Duration::from_secs(10), body.next()).await;
    assert!(matches!(first, Ok(Some(Ok(_)))), "{first:?}");

    psql(
        &shards.s0,
        &format!(
            "UPDATE rustdrive_catalog.tenant_placements SET shard_id = 's1', epoch = epoch + 1 \
             WHERE org_id = '{ORG_ZERO}'"
        ),
    );
    let ended = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(Ok(_)) = body.next().await {}
    })
    .await;
    assert!(ended.is_ok(), "the stream outlived the cut-over");
}

/// Task 4.3 over a live Pyloros: a grant removed through one node, for a tenant on `s1`, is
/// refused by another node within 2 s. Both nodes route the tenant to `s1`, whose event bus
/// feeds each node's decision-cache invalidator for that shard. Needs
/// `RUSTDRIVE_TEST_PYLOROS_{URL,CLIENT_ID,CLIENT_SECRET,USERS,ORG}` (two real accounts in one
/// organization; `tests/pyloros/rebac_contract.py --package rustdrive --test shards_runtime`
/// creates them); skipped when unset. Deletes its folder at the end.
#[tokio::test(flavor = "multi_thread")]
async fn a_permission_removed_on_s1_is_refused_by_another_node_within_two_seconds() {
    let Some(pyloros) = LivePyloros::from_env() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let Some(mut shards) = Shards::new(dir.path()).await else {
        return;
    };
    pyloros.configure(&mut shards.cluster);
    let (alice, bob) = (&pyloros.users[0], &pyloros.users[1]);
    shards.place([ORG_ZERO, &pyloros.org], alice).await;
    let (first, second) = (
        shards.cluster.start("api").await,
        shards.cluster.start("api").await,
    );
    let client = |node: &Node, who: &str| {
        let token = shards.token_of(who, &pyloros.org);
        Client::new(&node.url()).unwrap().with_token(token)
    };
    let (alice_1, bob_2) = (client(&first, alice), client(&second, bob));
    bob_2.list_drives(&PageQuery::default()).await.unwrap();
    let drives = alice_1.list_drives(&PageQuery::default()).await.unwrap();
    let folder = CreateFileRequest {
        name: "shared".into(),
        parent_id: drives.drives[0].root_id,
        kind: CreateKind::Folder,
        shortcut_target_id: None,
        description: None,
    };
    let shared = alice_1.create_file(&folder, None).await.unwrap().id;
    let grant = CreatePermissionRequest {
        subject: Subject {
            kind: SubjectType::User,
            id: bob.clone(),
        },
        role: ShareRole::Viewer,
    };
    let permission = alice_1.create_permission(shared, &grant).await.unwrap();
    read_until(&bob_2, shared, Some(200)).await;
    // Past the quiet period the grant started, the second node caches Bob's access.
    tokio::time::sleep(Duration::from_millis(WRITE_TIMEOUT_MS) + Duration::from_secs(2)).await;
    bob_2.get_file(shared).await.unwrap();

    alice_1
        .delete_permission(shared, permission.id)
        .await
        .unwrap();
    read_until(&bob_2, shared, Some(404)).await;
    alice_1.delete_file(shared).await.unwrap();
}

/// `authz.pyloros.write_timeout_ms` of the live nodes.
const WRITE_TIMEOUT_MS: u64 = 2000;

/// The live Pyloros `tests/pyloros/rebac_contract.py` names, or `None` when it names none.
struct LivePyloros {
    url: String,
    client_id: String,
    client_secret: String,
    users: Vec<String>,
    org: String,
}

impl LivePyloros {
    fn from_env() -> Option<Self> {
        let var = |name: &str| std::env::var(format!("RUSTDRIVE_TEST_PYLOROS_{name}")).ok();
        let found = (|| {
            Some(Self {
                url: var("URL")?,
                client_id: var("CLIENT_ID")?,
                client_secret: var("CLIENT_SECRET")?,
                users: var("USERS")?.split(',').map(str::to_owned).collect(),
                org: var("ORG")?,
            })
        })();
        if found.is_none() {
            eprintln!("skipping: RUSTDRIVE_TEST_PYLOROS_* unset (tests/pyloros/rebac_contract.py)");
        }
        found
    }

    fn configure(&self, cluster: &mut Cluster) {
        cluster.set("RUSTDRIVE_AUTHZ__BACKEND", "pyloros");
        cluster.set("RUSTDRIVE_AUTHZ__PYLOROS__URL", &self.url);
        cluster.set("RUSTDRIVE_AUTHZ__PYLOROS__CLIENT_ID", &self.client_id);
        cluster.set(
            "RUSTDRIVE_AUTHZ__PYLOROS__CLIENT_SECRET",
            &self.client_secret,
        );
        cluster.set(
            "RUSTDRIVE_AUTHZ__PYLOROS__WRITE_TIMEOUT_MS",
            &WRITE_TIMEOUT_MS.to_string(),
        );
        cluster.set("RUSTDRIVE_AUTHZ__CACHE_TTL_SECONDS", "60");
    }
}

/// Reads `file` until it answers `want`, for up to 2 s.
async fn read_until(client: &Client, file: uuid::Uuid, want: Option<u16>) {
    let start = Instant::now();
    loop {
        let status = match client.get_file(file).await {
            Ok(_) => Some(200),
            Err(err) => err.status(),
        };
        if status == want {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "still {status:?} after 2 s"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The replica database of `database_url`'s database at `replica_url`'s server, once the
/// replica has replayed its creation.
async fn replica_of(replica_url: &str, database_url: &str) -> String {
    let (_, name) = database_url.rsplit_once('/').unwrap();
    let (base, _) = replica_url.rsplit_once('/').unwrap();
    let url = format!("{base}/{name}");
    let started = Instant::now();
    loop {
        let ready = Command::new("psql")
            .args([url.as_str(), "-qtAc", "SELECT 1"])
            .output()
            .is_ok_and(|out| out.status.success());
        if ready {
            return url;
        }
        assert!(started.elapsed() < Duration::from_secs(30), "no replica");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// The names under `parent`.
async fn names(client: &Client, parent: uuid::Uuid) -> Vec<String> {
    let query = ListFilesQuery {
        parent_id: Some(parent),
        ..ListFilesQuery::default()
    };
    let list = client.list_files(&query).await.unwrap();
    list.files.into_iter().map(|f| f.name).collect()
}

/// Task 4.4: read-after-create with a delayed replica on `s0` and none on `s1`. Both shards'
/// databases live on the primary of `deploy/compose.replica.yaml`, whose replica applies WAL
/// two seconds late; only `s0` is given its replica. On each shard the client that created a
/// folder lists it at once; a client without a token reads `s0`'s lagging replica (no folder
/// yet), and `s1`'s primary (the folder). Needs `RUSTDRIVE_TEST_REPLICA_PRIMARY_URL`,
/// `RUSTDRIVE_TEST_REPLICA_URL` and `RUSTDRIVE_CONFORMANCE_ENDPOINT`; skipped when unset.
#[tokio::test(flavor = "multi_thread")]
async fn each_shard_reads_its_own_writes_with_a_delayed_replica_on_s0_only() {
    let var = |name: &str| std::env::var(name).ok();
    let (Some(primary), Some(replica), Some(s3)) = (
        var("RUSTDRIVE_TEST_REPLICA_PRIMARY_URL"),
        var("RUSTDRIVE_TEST_REPLICA_URL"),
        var("RUSTDRIVE_CONFORMANCE_ENDPOINT"),
    ) else {
        eprintln!(
            "skipping: RUSTDRIVE_TEST_REPLICA_PRIMARY_URL, RUSTDRIVE_TEST_REPLICA_URL or \
             RUSTDRIVE_CONFORMANCE_ENDPOINT unset"
        );
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let mut shards = Shards::on(&primary, &s3, dir.path()).await;
    shards.place([ORG_ZERO, ORG_ONE], USER).await;
    let replica_url = replica_of(&replica, &shards.s0).await;
    let cluster = &mut shards.cluster;
    cluster.set("RUSTDRIVE_DATABASE__SHARDS__S0__REPLICA_URL", &replica_url);
    cluster.set("RUSTDRIVE_DATABASE__SHARDS__S0__REPLICA_MAX_WAIT_MS", "200");
    let node = cluster.start("api").await;
    // Let the replica replay the provisioning, so only the next write is missing there.
    tokio::time::sleep(Duration::from_secs(3)).await;

    for (org, lagging) in [(ORG_ZERO, true), (ORG_ONE, false)] {
        let client = || {
            Client::new(&node.url())
                .unwrap()
                .with_token(shards.token(org))
        };
        let writer = client();
        let drives = writer.list_drives(&PageQuery::default()).await.unwrap();
        let root = drives.drives[0].root_id;
        let folder = CreateFileRequest {
            name: "fresh".into(),
            parent_id: root,
            kind: CreateKind::Folder,
            shortcut_target_id: None,
            description: None,
        };
        let started = Instant::now();
        writer.create_file(&folder, None).await.unwrap();
        assert_eq!(
            names(&writer, root).await,
            ["fresh"],
            "{org}: read after create"
        );
        let unseen = names(&client(), root).await.is_empty();
        assert!(started.elapsed() < Duration::from_millis(1500), "too slow");
        assert_eq!(unseen, lagging, "{org}: a tokenless read");
    }
}
