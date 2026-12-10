//! The served binary resolves tenants: a valid token's first request provisions the tenant and
//! the caller's personal drive. (Regression: `serve` shipped with a placeholder resolver that
//! answered 503 to every authenticated request.) Concurrent first requests on two api
//! processes create one tenant, the installation-wide rate limits live in the catalog, and a
//! catalog with its own database is a readiness dependency (phase 8, task 2.4).
//!
//! These processes serve one shard, which provisions without the catalog (`Provisioner::new`).
//! A node with several shards places through the catalog (`Provisioner::through_catalog`,
//! `wiring/routing.rs`); its placement steps are covered on two Postgres shards in
//! `crates/adapters/postgres/tests/tenancy.rs`, not yet by two processes here.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (and `psql`) and `RUSTDRIVE_CONFORMANCE_ENDPOINT` (an S3
//! store with the dev credentials); skipped when either is unset.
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
use support::node::{Cluster, TestDatabase};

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
    assert_eq!(scalar(db, "SELECT count(*) FROM public.rate_limits"), 0);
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
