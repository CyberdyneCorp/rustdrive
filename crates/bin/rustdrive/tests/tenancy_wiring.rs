//! The served binary resolves tenants: a valid token's first request provisions the tenant and
//! the caller's personal drive. (Regression: `serve` shipped with a placeholder resolver that
//! answered 503 to every authenticated request.) Concurrent first requests on two api
//! processes create one tenant, the installation-wide rate limits live in the catalog, and a
//! catalog with its own database is a readiness dependency (phase 8, task 2.4).
//!
//! Those processes serve one shard, which provisions without the catalog (`Provisioner::new`).
//! Nodes with two shards place through the catalog (`Provisioner::through_catalog`, phase 8,
//! task 2.2, decision T8): ten first requests on two such processes create one tenant on one
//! shard; the policy weighs each shard's placements, never picks a closed shard and honours a
//! pre-placement; and a placement left `provisioning` (a node that stopped after the catalog
//! insert, simulated by inserting the row it would have left) is completed by the next request
//! with the tenant it names. The placement steps, the injected fault included, are
//! also covered against the adapters in `crates/adapters/postgres/tests/tenancy.rs`.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (and `psql`); the single-shard tests also need
//! `RUSTDRIVE_CONFORMANCE_ENDPOINT` (an S3 store with the dev credentials). The two-shard nodes
//! run without an object store: provisioning and listing drives touch no content. Skipped when
//! a variable is unset.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::net::TcpListener;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use rustdrive_client::Client;
use rustdrive_client::types::PageQuery;
use rustdrive_client::types::drives::DriveKind;

use support::issuer::TestIssuer;
use support::node::{Cluster, Node, TestDatabase};

/// The admin URL and the S3 endpoint, or `None` (the test skips).
fn environment() -> Option<(String, String)> {
    let (Ok(admin_url), Ok(s3)) = (
        std::env::var("RUSTDRIVE_TEST_DATABASE_URL"),
        std::env::var("RUSTDRIVE_CONFORMANCE_ENDPOINT"),
    ) else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL or RUSTDRIVE_CONFORMANCE_ENDPOINT unset");
        return None;
    };
    Some((admin_url, s3))
}

/// One number `sql` answers on `url`.
fn scalar(url: &str, sql: &str) -> i64 {
    let out = Command::new("psql")
        .args([url, "-tA", "-c", sql])
        .output()
        .expect("psql is needed");
    assert!(out.status.success(), "{sql}");
    String::from_utf8(out.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_request_provisions_the_tenant_and_a_personal_drive() {
    let Some((admin_url, s3)) = environment() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
    let cluster = Cluster::new(TestDatabase::new(&admin_url), &s3, &issuer.url, dir.path()).await;
    let node = cluster.start("api").await;
    let token = issuer.member_token("user-1", "org-wiring", Duration::from_secs(600));
    let client = Client::new(&node.url()).unwrap().with_token(token);

    let drives = client.list_drives(&PageQuery::default()).await.unwrap();
    assert_eq!(drives.drives.len(), 1, "{drives:?}");
    assert_eq!(drives.drives[0].kind, DriveKind::Personal);
    assert_eq!(drives.drives[0].owner.as_deref(), Some("user-1"));
}

/// Ten first requests at once, alternating between two api processes, for two users. The
/// single-shard path: the shard's unique index on the organization decides.
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_first_requests_on_two_processes_create_one_tenant() {
    let Some((admin_url, s3)) = environment() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
    let cluster = Cluster::new(TestDatabase::new(&admin_url), &s3, &issuer.url, dir.path()).await;
    let nodes = [cluster.start("api").await, cluster.start("api").await];
    let requests = (0..10).map(|i| {
        let user = ["alice", "bob"][i / 5];
        let token = issuer.member_token(user, "org-race", Duration::from_secs(600));
        let client = Client::new(&nodes[i % 2].url()).unwrap().with_token(token);
        tokio::spawn(async move { client.list_drives(&PageQuery::default()).await })
    });
    for joined in futures::future::join_all(requests).await {
        let drives = joined.unwrap().unwrap();
        assert_eq!(drives.drives.len(), 1, "{drives:?}");
    }

    let db = cluster.database_url();
    assert_eq!(
        scalar(db, "SELECT count(*) FROM tenants WHERE org_id = 'org-race'"),
        1
    );
    let personal = "SELECT count(*) FROM drives WHERE kind = 'personal'";
    assert_eq!(scalar(db, personal), 2);
    let created = "SELECT count(*) FROM events WHERE kind = 'tenant.created'";
    assert_eq!(scalar(db, created), 1);
}

/// Failed share-link opens on one process count on the other: the window lives in the
/// catalog (`rustdrive migrate` created it in the same database), not in the shard's table.
#[tokio::test(flavor = "multi_thread")]
async fn rate_limit_windows_are_shared_through_the_catalog() {
    let Some((admin_url, s3)) = environment() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
    let mut cluster =
        Cluster::new(TestDatabase::new(&admin_url), &s3, &issuer.url, dir.path()).await;
    cluster.set("RUSTDRIVE_LINKS__FAILED_OPENS_PER_MINUTE", "3");
    let nodes = [cluster.start("api").await, cluster.start("api").await];
    let http = Arc::new(reqwest::Client::new());
    let open = |node: usize| {
        let url = format!("{}/v1/s/{}", nodes[node].url(), "A".repeat(43));
        let http = http.clone();
        async move { http.get(url).send().await.unwrap().status().as_u16() }
    };

    for node in [0, 1, 0] {
        assert_eq!(open(node).await, 404);
    }
    assert_eq!(
        open(1).await,
        429,
        "the third failure on either node blocks"
    );

    let db = cluster.database_url();
    let in_catalog = "SELECT count(*) FROM rustdrive_catalog.rate_limits";
    assert_eq!(scalar(db, in_catalog), 1);
    let on_shard = "SELECT count(*) FROM pg_class WHERE oid = to_regclass('public.rate_limits')";
    assert_eq!(
        scalar(db, on_shard),
        0,
        "the shard's table is dropped (1210)"
    );
}

/// With `database.catalog.url` set, `/readyz` names `catalog` while it is unreachable (the
/// share-link limits would fail), and reports it ready once it answers with a current schema.
#[tokio::test(flavor = "multi_thread")]
async fn a_catalog_of_its_own_is_a_readiness_dependency() {
    let Some((admin_url, s3)) = environment() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
    let cluster = Cluster::new(TestDatabase::new(&admin_url), &s3, &issuer.url, dir.path()).await;
    let within = Duration::from_secs(30);

    let down = "postgres://rustdrive:rustdrive@127.0.0.1:1/none".to_owned();
    let node = cluster.spawn("api", &[("RUSTDRIVE_DATABASE__CATALOG__URL", down)]);
    let body: serde_json::Value = serde_json::from_str(&node.readiness(503, within).await).unwrap();
    assert_eq!(body["failing"], serde_json::json!(["catalog"]), "{body}");
    drop(node);

    // `rustdrive migrate` put the catalog schema in the cluster's database.
    let up = cluster.database_url().to_owned();
    let node = cluster.spawn("api", &[("RUSTDRIVE_DATABASE__CATALOG__URL", up)]);
    let body = node.readiness(200, within).await;
    assert!(body.contains("\"catalog\":\"ok\""), "{body}");
}

// Phase 8, task 2.2: placement through the catalog on nodes serving shards `s0` and `s1`.

/// The text `sql` answers on `url`.
fn text(url: &str, sql: &str) -> String {
    let out = Command::new("psql")
        .args([url, "-tA", "-v", "ON_ERROR_STOP=1", "-c", sql])
        .output()
        .expect("psql is needed");
    assert!(out.status.success(), "{sql}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// An installation of two shards: `s0` (holding the catalog) set up by `catalog init` and `s1`
/// added by `shard add`, as an operator would, and nodes configured with both.
struct TwoShards {
    cluster: Cluster,
    issuer: Arc<TestIssuer>,
    s0: String,
    s1: String,
    /// Dropped after the cluster's nodes.
    _s1_db: TestDatabase,
    _dir: tempfile::TempDir,
}

impl TwoShards {
    fn new() -> Option<Self> {
        let Ok(admin) = std::env::var("RUSTDRIVE_TEST_DATABASE_URL") else {
            eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL unset");
            return None;
        };
        let dir = tempfile::tempdir().unwrap();
        let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
        let s1_db = TestDatabase::new(&admin);
        let cluster =
            Cluster::without_object_store(TestDatabase::new(&admin), &issuer.url, dir.path());
        let (s0, s1) = (cluster.database_url().to_owned(), s1_db.url.clone());
        let url_file = dir.path().join("s1.url");
        std::fs::write(&url_file, &s1).unwrap();
        let mut shards = Self {
            cluster,
            issuer,
            s0: s0.clone(),
            s1: s1.clone(),
            _s1_db: s1_db,
            _dir: dir,
        };
        shards.admin(&["catalog", "init"]);
        shards.admin(&[
            "shard",
            "add",
            "s1",
            "--url-file",
            url_file.to_str().unwrap(),
        ]);
        // From here on the nodes serve both shards and place through the catalog.
        shards.cluster.unset("RUSTDRIVE_DATABASE__URL");
        shards
            .cluster
            .set("RUSTDRIVE_DATABASE__SHARDS__S0__URL", &s0);
        shards
            .cluster
            .set("RUSTDRIVE_DATABASE__SHARDS__S1__URL", &s1);
        Some(shards)
    }

    /// `rustdrive admin <args>`, which must succeed.
    fn admin(&self, args: &[&str]) {
        let args: Vec<&str> = ["admin"].iter().chain(args).copied().collect();
        let out = self.cluster.run(&args);
        assert!(out.status.success(), "{args:?}: {out:?}");
    }

    /// An api node serving both shards, once it answers. Without an object store `/readyz`
    /// is 503 (`blob_store`), and nothing else may fail.
    async fn node(&self) -> Node {
        let node = self.cluster.spawn("api", &[]);
        let body = node.readiness(503, Duration::from_secs(30)).await;
        let body: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["failing"], serde_json::json!(["blob_store"]), "{body}");
        assert!(body.get("degraded").is_none(), "{body}");
        node
    }

    /// The drives `user` of `org` lists through `node` (its first request provisions).
    async fn drives(&self, node: &Node, user: &str, org: &str) -> usize {
        let token = self
            .issuer
            .member_token(user, org, Duration::from_secs(600));
        let client = Client::new(&node.url()).unwrap().with_token(token);
        let drives = client.list_drives(&PageQuery::default()).await.unwrap();
        drives.drives.len()
    }

    /// `org`'s placement as `shard state tenant`.
    fn placement(&self, org: &str) -> String {
        text(
            &self.s0,
            &format!(
                "SELECT shard_id || ' ' || state || ' ' || tenant_id \
                 FROM rustdrive_catalog.tenant_placements WHERE org_id = '{org}'"
            ),
        )
    }

    /// `org`'s placement: its shard, once it is `active`.
    fn shard_of(&self, org: &str) -> String {
        let placement = self.placement(org);
        let fields: Vec<&str> = placement.split(' ').collect();
        assert_eq!(fields.get(1), Some(&"active"), "{org}: {placement}");
        fields[0].to_owned()
    }

    /// `org`'s tenants on `s0` and on `s1`.
    fn tenants(&self, org: &str) -> [i64; 2] {
        let sql = format!("SELECT count(*) FROM tenants WHERE org_id = '{org}'");
        [scalar(&self.s0, &sql), scalar(&self.s1, &sql)]
    }

    /// `n` placements on `shard` of tenants that exist only in the catalog, which the
    /// placement policy counts.
    fn seed_placements(&self, shard: &str, n: usize) {
        for i in 0..n {
            let short = format!("seed{shard}{i}");
            text(
                &self.s0,
                &format!(
                    "INSERT INTO rustdrive_catalog.tenant_placements \
                     (tenant_id, org_id, short_id, shard_id, state) \
                     VALUES (gen_random_uuid(), 'seed-{short}', '{short}', '{shard}', 'active')"
                ),
            );
        }
    }
}

/// Ten first requests at once, alternating between two api processes that serve both shards,
/// for two users: one placement, one tenant on its shard and none on the other, one personal
/// drive per user and one `tenant.created`.
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_first_requests_on_two_sharded_processes_create_one_tenant_on_one_shard() {
    let Some(shards) = TwoShards::new() else {
        return;
    };
    let nodes = [shards.node().await, shards.node().await];
    let requests = (0..10).map(|i| {
        let user = ["alice", "bob"][i / 5];
        let token = shards
            .issuer
            .member_token(user, "org-race", Duration::from_secs(600));
        let client = Client::new(&nodes[i % 2].url()).unwrap().with_token(token);
        tokio::spawn(async move { client.list_drives(&PageQuery::default()).await })
    });
    for joined in futures::future::join_all(requests).await {
        let drives = joined.unwrap().unwrap();
        assert_eq!(drives.drives.len(), 1, "{drives:?}");
    }

    let shard = shards.shard_of("org-race");
    let (on, off) = if shard == "s0" {
        (&shards.s0, &shards.s1)
    } else {
        (&shards.s1, &shards.s0)
    };
    let tenants = "SELECT count(*) FROM tenants WHERE org_id = 'org-race'";
    assert_eq!((scalar(on, tenants), scalar(off, tenants)), (1, 0));
    let personal = "SELECT count(*) FROM drives WHERE kind = 'personal'";
    assert_eq!((scalar(on, personal), scalar(off, personal)), (2, 0));
    let created = "SELECT count(*) FROM events WHERE kind = 'tenant.created'";
    assert_eq!((scalar(on, created), scalar(off, created)), (1, 0));
    let placements = "SELECT count(*) FROM rustdrive_catalog.tenant_placements";
    assert_eq!(scalar(&shards.s0, placements), 1);
}

/// `least_tenants` weighs each shard's placements (2 on `s0` of weight 1 against 3 on `s1` of
/// weight 2: `s1`), never picks a shard closed to new tenants (`s1`, though now far lighter),
/// and a pre-placement lands on its shard even when that shard is closed.
#[tokio::test(flavor = "multi_thread")]
async fn placement_weighs_shards_skips_a_closed_one_and_honours_a_pre_placement() {
    let Some(shards) = TwoShards::new() else {
        return;
    };
    shards.seed_placements("s0", 2);
    shards.seed_placements("s1", 3);
    shards.admin(&["shard", "set", "s1", "--weight", "2"]);
    let node = shards.node().await;
    assert_eq!(shards.drives(&node, "alice", "org-weighed").await, 1);
    assert_eq!(shards.shard_of("org-weighed"), "s1");
    assert_eq!(shards.tenants("org-weighed"), [0, 1]);
    drop(node);

    let s1 = [
        "shard",
        "set",
        "s1",
        "--weight",
        "100",
        "--accepts-tenants",
        "false",
    ];
    shards.admin(&s1);
    shards.admin(&["tenant", "place", "--org", "org-placed", "--shard", "s1"]);
    let node = shards.node().await;
    assert_eq!(shards.drives(&node, "alice", "org-closed").await, 1);
    assert_eq!(
        shards.shard_of("org-closed"),
        "s0",
        "s1 takes no new tenant"
    );
    assert_eq!(shards.tenants("org-closed"), [1, 0]);
    assert_eq!(shards.drives(&node, "alice", "org-placed").await, 1);
    assert_eq!(shards.shard_of("org-placed"), "s1", "pre-placed");
    assert_eq!(shards.tenants("org-placed"), [0, 1]);
}

/// A node that stored the placement and stopped before provisioning (step 1 of T8 done, step 2
/// not) leaves it `provisioning`: the next request provisions the tenant it names on its shard
/// and marks it `active`. The crash is simulated by inserting the row step 1 would have left;
/// the adapter-level test of the same name in `crates/adapters/postgres/tests/tenancy.rs`
/// injects the fault between the two steps.
#[tokio::test(flavor = "multi_thread")]
async fn a_placement_left_provisioning_is_completed_by_the_next_request() {
    let Some(shards) = TwoShards::new() else {
        return;
    };
    let tenant = uuid::Uuid::new_v4();
    text(
        &shards.s0,
        &format!(
            "INSERT INTO rustdrive_catalog.tenant_placements \
             (tenant_id, org_id, short_id, shard_id, state) \
             VALUES ('{tenant}', 'org-crash', 'crash0000001', 's1', 'provisioning')"
        ),
    );
    let node = shards.node().await;
    assert_eq!(shards.drives(&node, "alice", "org-crash").await, 1);
    assert_eq!(shards.placement("org-crash"), format!("s1 active {tenant}"));
    assert_eq!(shards.tenants("org-crash"), [0, 1]);
    let row = text(
        &shards.s1,
        "SELECT id || ' ' || short_id FROM tenants WHERE org_id = 'org-crash'",
    );
    assert_eq!(
        row,
        format!("{tenant} crash0000001"),
        "the placement's tenant"
    );
}
