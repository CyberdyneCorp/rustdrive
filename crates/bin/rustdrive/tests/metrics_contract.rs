//! The metrics contract against real nodes (phase 7, task 3.4 and the leader part of 1.1;
//! decisions S2 and S12).
//!
//! - An `api,worker` node exposes on `/metrics` every metric `deploy/observability/metrics.yaml`
//!   lists for those roles without a `condition`, whatever its owner.
//! - A download through the API raises `rustdrive_download_bytes_total{interface="api"}` by at
//!   least its size: 4 MiB here, 1 GiB in the ignored variant (`RUSTDRIVE_METRICS_DOWNLOAD_BYTES`
//!   overrides it).
//! - Of two worker nodes, exactly one reports `rustdrive_singleton_held{task} 1` per task.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (Postgres whose role may create databases, and `psql`)
//! and `RUSTDRIVE_CONFORMANCE_ENDPOINT` (an S3 store with the dev credentials); skips without.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustdrive_client::types::PageQuery;
use rustdrive_client::types::drives::DriveKind;
use rustdrive_client::{Client, DownloadOptions, NewUpload, UploadTarget};
use uuid::Uuid;

use support::issuer::TestIssuer;
use support::node::{Cluster, Node, TestDatabase};

const CONTRACT: &str = include_str!("../../../../deploy/observability/metrics.yaml");

/// One metric of the contract, as far as this test needs it.
#[derive(Debug, Default)]
struct Metric {
    name: String,
    roles: Vec<String>,
    conditional: bool,
}

/// The `metrics:` list of the contract. A small line reader: every entry starts with
/// `  - name:` and its `roles` and `condition` keys are one-line values.
fn contract() -> Vec<Metric> {
    let mut metrics: Vec<Metric> = Vec::new();
    for line in CONTRACT.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix("- name:") {
            metrics.push(Metric {
                name: name.trim().to_owned(),
                ..Metric::default()
            });
        }
        let Some(metric) = metrics.last_mut() else {
            continue;
        };
        if let Some(roles) = line.strip_prefix("roles:") {
            let roles = roles.trim().trim_start_matches('[').trim_end_matches(']');
            metric.roles = roles.split(',').map(|r| r.trim().to_owned()).collect();
        } else if line.starts_with("condition:") {
            metric.conditional = true;
        }
    }
    metrics
}

/// The names a node running `roles` must expose.
fn expected(roles: &[&str]) -> BTreeSet<String> {
    contract()
        .into_iter()
        .filter(|m| m.roles.iter().any(|r| roles.contains(&r.as_str())))
        .filter(|m| !m.conditional)
        .map(|m| m.name)
        .collect()
}

/// The metric names a scrape lists (`# TYPE <name> <type>` lines).
fn exposed(text: &str) -> BTreeSet<String> {
    text.lines()
        .filter_map(|l| l.strip_prefix("# TYPE "))
        .filter_map(|l| l.split_whitespace().next())
        .map(str::to_owned)
        .collect()
}

/// The value of the series `series` (name and labels as rendered), if listed.
fn value(text: &str, series: &str) -> Option<f64> {
    text.lines()
        .find_map(|l| l.strip_prefix(series)?.strip_prefix(' '))
        .and_then(|v| v.trim().parse().ok())
}

/// `rustdrive_singleton_held` of a scrape, by task.
fn held(text: &str) -> BTreeMap<String, u32> {
    text.lines()
        .filter_map(|l| l.strip_prefix("rustdrive_singleton_held{task=\""))
        .filter_map(|l| l.split_once("\"} "))
        .map(|(task, v)| (task.to_owned(), v.trim().parse().unwrap()))
        .collect()
}

#[test]
fn the_contract_names_this_streams_metrics() {
    let names = expected(&["api", "worker"]);
    for name in [
        "rustdrive_http_requests_total",
        "rustdrive_download_bytes_total",
        "rustdrive_jobs_dead",
        "rustdrive_singleton_held",
        "rustdrive_db_pool_connections",
    ] {
        assert!(names.contains(name), "{name} in {names:?}");
    }
    assert!(!names.contains("rustdrive_hook_runs_total"), "conditional");
}

/// A cluster on the test services, with an issuer and a member token; `None` without them.
struct Env {
    cluster: Cluster,
    issuer: Arc<TestIssuer>,
    _dir: tempfile::TempDir,
}

impl Env {
    async fn new() -> Option<Self> {
        let (Ok(db), Ok(s3)) = (
            std::env::var("RUSTDRIVE_TEST_DATABASE_URL"),
            std::env::var("RUSTDRIVE_CONFORMANCE_ENDPOINT"),
        ) else {
            eprintln!("skipped: RUSTDRIVE_TEST_DATABASE_URL and RUSTDRIVE_CONFORMANCE_ENDPOINT");
            return None;
        };
        let dir = tempfile::tempdir().unwrap();
        let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
        let cluster = Cluster::new(TestDatabase::new(&db), &s3, &issuer.url, dir.path()).await;
        Some(Self {
            cluster,
            issuer,
            _dir: dir,
        })
    }

    fn client(&self, node: &Node) -> Client {
        let token =
            self.issuer
                .member_token("metrics-user", "org-metrics", Duration::from_hours(1));
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(600))
            .build()
            .unwrap();
        Client::with_http(http, &node.url())
            .unwrap()
            .with_token(&token)
    }
}

/// Uploads `size` bytes through the resumable upload, downloads them, and returns how much
/// `rustdrive_download_bytes_total{interface="api"}` rose meanwhile.
async fn round_trip(node: &Node, client: &Client, size: u64) -> f64 {
    let file = upload(client, size).await;
    let series = r#"rustdrive_download_bytes_total{interface="api"}"#;
    let before = value(&node.scrape().await, series).unwrap();
    let mut body = client
        .download(file, &DownloadOptions::default())
        .await
        .unwrap()
        .expect("content");
    let mut received = 0;
    while let Some(bytes) = body.chunk().await.unwrap() {
        received += bytes.len() as u64;
    }
    assert_eq!(received, size);
    value(&node.scrape().await, series).unwrap() - before
}

/// A new file of `size` zero bytes in the caller's personal drive.
async fn upload(client: &Client, size: u64) -> Uuid {
    let drives = client.list_drives(&PageQuery::default()).await.unwrap();
    let personal = drives
        .drives
        .iter()
        .find(|d| d.kind == DriveKind::Personal)
        .expect("a personal drive");
    let upload = NewUpload {
        target: UploadTarget::NewFile {
            parent_id: personal.root_id,
            name: format!("metrics-{}.bin", Uuid::new_v4()),
        },
        length: size,
        mime_type: Some("application/octet-stream".into()),
    };
    let id = client.create_upload(&upload).await.unwrap();
    let multiple = client
        .upload_options()
        .await
        .unwrap()
        .chunk_multiple
        .unwrap();
    let chunk = multiple * 10;
    let mut offset = 0;
    let mut file = None;
    while offset < size {
        let len = chunk.min(size - offset);
        let stored = client
            .append_chunk(id, offset, vec![0; usize::try_from(len).unwrap()])
            .await
            .unwrap();
        offset = stored.offset;
        file = stored.file_id.or(file);
    }
    file.expect("the last chunk commits the file")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sites_node_exposes_every_contract_metric_of_its_role() {
    let Some(mut env) = Env::new().await else {
        return;
    };
    env.cluster
        .set("RUSTDRIVE_SITES__DOMAIN", "sites.localhost");
    // Waiting for it to be ready sends requests through its router.
    let node = env.cluster.start_sites().await;
    let text = node.scrape().await;
    let missing: Vec<_> = expected(&["sites"])
        .difference(&exposed(&text))
        .cloned()
        .collect();
    assert!(missing.is_empty(), "missing {missing:?} in\n{text}");
    assert!(
        text.contains(r#"role="sites""#),
        "requests carry the sites role"
    );
    assert_eq!(
        value(
            &text,
            r#"rustdrive_download_bytes_total{interface="sites"}"#
        ),
        Some(0.0)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_api_worker_node_exposes_every_contract_metric_of_its_roles() {
    let Some(env) = Env::new().await else {
        return;
    };
    let node = env.cluster.start("api,worker").await;
    let client = env.client(&node);
    let size = 4 << 20;
    let rose = round_trip(&node, &client, size).await;
    #[allow(clippy::cast_precision_loss, reason = "4 MiB")]
    let size = size as f64;
    assert!(
        rose >= size,
        "the api download series rose by {rose}, sent {size}"
    );

    let text = node.scrape().await;
    let missing: Vec<_> = expected(&["api", "worker"])
        .difference(&exposed(&text))
        .cloned()
        .collect();
    assert!(missing.is_empty(), "missing {missing:?} in\n{text}");
    assert!(
        text.contains(r#"route="/v1/drives",method="GET",status_class="2xx""#),
        "requests are labelled by route template"
    );
    assert!(!held(&text).is_empty(), "the worker reports its singletons");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "moves 1 GiB through a node; run with --ignored (RUSTDRIVE_METRICS_DOWNLOAD_BYTES)"]
async fn a_one_gib_download_raises_the_api_series_by_one_gib() {
    let Some(env) = Env::new().await else {
        return;
    };
    let size: u64 = std::env::var("RUSTDRIVE_METRICS_DOWNLOAD_BYTES")
        .map_or(1 << 30, |v| v.parse().expect("a byte count"));
    let node = env.cluster.start("api").await;
    let rose = round_trip(&node, &env.client(&node), size).await;
    #[allow(clippy::cast_precision_loss, reason = "exact below 2^53")]
    let size = size as f64;
    assert!(
        rose >= size,
        "the api download series rose by {rose}, sent {size}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn exactly_one_of_two_workers_holds_each_singleton() {
    let Some(env) = Env::new().await else {
        return;
    };
    let a = env.cluster.start("api,worker").await;
    let b = env.cluster.start("api,worker").await;
    let start = Instant::now();
    loop {
        let (on_a, on_b) = (held(&a.scrape().await), held(&b.scrape().await));
        let tasks: BTreeSet<&String> = on_a.keys().chain(on_b.keys()).collect();
        let sums: BTreeMap<&String, u32> = tasks
            .iter()
            .map(|t| (*t, on_a.get(*t).unwrap_or(&0) + on_b.get(*t).unwrap_or(&0)))
            .collect();
        let settled = on_a.len() == on_b.len() && sums.values().all(|s| *s == 1);
        if settled && sums.contains_key(&"audit.writer".to_owned()) {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "holders per task never settled at one: {sums:?}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}
