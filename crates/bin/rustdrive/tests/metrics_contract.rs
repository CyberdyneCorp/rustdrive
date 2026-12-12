//! The metrics contract against real nodes (phase 7, task 3.4 and the leader part of 1.1;
//! decisions S2 and S12).
//!
//! - An `api,worker` node exposes on `/metrics` every metric `deploy/observability/metrics.yaml`
//!   lists for those roles without a `condition`, whatever its owner.
//! - A download through the API raises `rustdrive_download_bytes_total{interface="api"}` by at
//!   least its size: 4 MiB here, 1 GiB in the ignored variant (`RUSTDRIVE_METRICS_DOWNLOAD_BYTES`
//!   overrides it).
//! - Of two worker nodes, exactly one reports `rustdrive_singleton_held{task,shard} 1` per task.
//! - Phase 8 (decision T22): an `api,worker` node configured with shards `s0` and `s1` exposes
//!   every contract metric of its roles whose condition shards satisfy, once its owner stream
//!   emits it (the contract marks the others pending); a contract metric with a `shard` label
//!   has series for both shards; every exposed label is in the contract, and none names a
//!   tenant. `a_two_shard_node_labels_every_t22_series_per_shard` checks the pinned T22 set
//!   (`SHARD_LABELLED`) for both shards.
//! - Phase 9 (decision L18, task 6.2): a `worker` node running an online move of a writing
//!   tenant exposes every L18 series (`L18`), those whose contract labels include `shard` with
//!   one, none with a tenant label.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (Postgres whose role may create databases, and `psql`)
//! and `RUSTDRIVE_CONFORMANCE_ENDPOINT` (an S3 store with the dev credentials); skips without.
//! The phase-9 test needs only the logical pair of `scripts/pg_logical_pair.sh` (its `env`
//! variables) and `psql`; it skips without them.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::content::ContentKeys;
use rustdrive_application::fakes::{FakeBlobStore, FakeHooks, FakeKms};
use rustdrive_application::metadata_schemas::JsonSchemaValidator;
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::tenant_moves::{
    MoveId, MoveMode, MoveStore as _, NewMove, VerifyMode,
};
use rustdrive_application::usecases::drives::list_drives;
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::tree::{CreateFolder, create_folder};
use rustdrive_application::{AppError, ErrorCode, RequestContext, Services, Settings};
use rustdrive_client::types::PageQuery;
use rustdrive_client::types::drives::DriveKind;
use rustdrive_client::{Client, DownloadOptions, NewUpload, UploadTarget};
use rustdrive_domain::shard::{PlacementEpoch, Shard, ShardId};
use rustdrive_domain::{OrgId, Role, Scope, SubjectId, TenantId};
use rustdrive_postgres::catalog::{CatalogDb, PgMoveStore, PgTenantDirectory};
use rustdrive_postgres::{
    Database, DbSettings, PgAuditLog, PgAuthz, PgRateLimiter, PgSearchIndex, PgUnitOfWork,
};
use uuid::Uuid;

use support::issuer::TestIssuer;
use support::node::{Cluster, Node, TestDatabase, free_port};

const CONTRACT: &str = include_str!("../../../../deploy/observability/metrics.yaml");

/// The condition of the phase-8 series no stream emits yet; the owner stream drops the
/// condition line when it lands.
const PENDING: &str = "emitted once the owning phase-8 stream lands";
/// The condition a node configured with shards satisfies.
const SHARDS_CONFIGURED: &str = "shards are configured";
/// The series decision T22 gives one series per shard (pools, jobs, singletons, replica reads,
/// shard readiness), pinned here so a stream that never labels them cannot pass by leaving the
/// contract unchanged.
const SHARD_LABELLED: [&str; 8] = [
    "rustdrive_db_pool_connections",
    "rustdrive_jobs_ready",
    "rustdrive_jobs_running",
    "rustdrive_jobs_dead",
    "rustdrive_jobs_oldest_ready_seconds",
    "rustdrive_singleton_held",
    "rustdrive_replica_reads_total",
    "rustdrive_shard_ready",
];
/// Labels that would name a tenant (decision T22: never a tenant label).
const TENANT_LABELS: [&str; 6] = [
    "tenant",
    "tenant_id",
    "org",
    "org_id",
    "organization",
    "organization_id",
];

/// One metric of the contract, as far as this test needs it.
#[derive(Debug, Default)]
struct Metric {
    name: String,
    roles: Vec<String>,
    labels: Vec<String>,
    condition: Option<String>,
}

impl Metric {
    /// Whether a node, configured with shards or not, must expose it.
    fn required(&self, sharded: bool) -> bool {
        match &self.condition {
            None => true,
            Some(c) => sharded && c.starts_with(SHARDS_CONFIGURED) && !c.contains(PENDING),
        }
    }
}

/// `[a, b]` as a list of strings.
fn inline_list(value: &str) -> Vec<String> {
    let value = value.trim().trim_start_matches('[').trim_end_matches(']');
    value
        .split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The `metrics:` list of the contract. A small line reader: every entry starts with
/// `  - name:` and its `roles`, `labels` and `condition` keys are one-line values.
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
            metric.roles = inline_list(roles);
        } else if let Some(labels) = line.strip_prefix("labels:") {
            metric.labels = inline_list(labels);
        } else if let Some(condition) = line.strip_prefix("condition:") {
            metric.condition = Some(condition.trim().to_owned());
        }
    }
    metrics
}

/// The names a node running `roles` must expose, configured with shards or not.
fn expected_for(roles: &[&str], sharded: bool) -> BTreeSet<String> {
    contract()
        .into_iter()
        .filter(|m| m.roles.iter().any(|r| roles.contains(&r.as_str())))
        .filter(|m| m.required(sharded))
        .map(|m| m.name)
        .collect()
}

/// The names a node of one database running `roles` must expose.
fn expected(roles: &[&str]) -> BTreeSet<String> {
    expected_for(roles, false)
}

/// The labels of a series line (`name{a="x",b="y"} 1`), values unescaped; empty without
/// braces. Values may hold any character (`route="/v1/files/{fileId}"`).
fn series_labels(line: &str) -> Vec<(String, String)> {
    let Some((_, rest)) = line.split_once('{') else {
        return Vec::new();
    };
    let mut labels = Vec::new();
    let mut chars = rest.chars();
    loop {
        let key: String = chars.by_ref().take_while(|c| *c != '=').collect();
        if key.is_empty() || key.starts_with('}') || chars.next() != Some('"') {
            return labels;
        }
        labels.push((key, quoted(&mut chars)));
        if chars.next() != Some(',') {
            return labels;
        }
    }
}

/// The rest of a quoted label value, after its opening quote.
fn quoted(chars: &mut std::str::Chars<'_>) -> String {
    let mut value = String::new();
    while let Some(c) = chars.next() {
        match c {
            '\\' => value.extend(chars.next()),
            '"' => break,
            c => value.push(c),
        }
    }
    value
}

/// The contract metric a series belongs to: its name, or a histogram's or summary's
/// `_bucket`, `_sum` or `_count` series.
fn contract_metric<'a>(series: &str, metrics: &'a [Metric]) -> Option<&'a Metric> {
    metrics.iter().find(|m| m.name == series).or_else(|| {
        let base = ["_bucket", "_sum", "_count"]
            .iter()
            .find_map(|suffix| series.strip_suffix(suffix))?;
        metrics.iter().find(|m| m.name == base)
    })
}

/// Every contract series of a scrape: its metric and its labels.
fn contract_series<'a>(
    text: &str,
    metrics: &'a [Metric],
) -> Vec<(&'a Metric, Vec<(String, String)>)> {
    text.lines()
        .filter(|l| l.starts_with("rustdrive_"))
        .filter_map(|l| {
            let name = l.split(['{', ' ']).next()?;
            Some((contract_metric(name, metrics)?, series_labels(l)))
        })
        .collect()
}

/// Every label a scrape shows on a contract metric is in the contract (or `le`/`quantile`),
/// and none names a tenant.
fn assert_labels_in_contract(text: &str) {
    let metrics = contract();
    for (metric, labels) in contract_series(text, &metrics) {
        for (label, _) in labels {
            assert!(
                !TENANT_LABELS.contains(&label.as_str()),
                "{} has a tenant label '{label}'",
                metric.name
            );
            assert!(
                metric.labels.contains(&label) || label == "le" || label == "quantile",
                "{} exposes label '{label}', not in the contract's {:?}",
                metric.name,
                metric.labels
            );
        }
    }
}

/// The shards each exposed contract metric with a `shard` label has series for, by name.
fn shards_by_metric(text: &str) -> BTreeMap<String, BTreeSet<String>> {
    let metrics = contract();
    let mut shards: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (metric, labels) in contract_series(text, &metrics) {
        if !metric.labels.iter().any(|l| l == "shard") {
            continue;
        }
        let entry = shards.entry(metric.name.clone()).or_default();
        entry.extend(
            labels
                .into_iter()
                .filter(|(k, _)| k == "shard")
                .map(|(_, v)| v),
        );
    }
    shards
}

/// Every per-shard series of the scrape has a series for both shards, `s0` and `s1`.
fn every_shard_seen(text: &str) -> bool {
    shards_by_metric(text)
        .values()
        .all(|shards| shards.len() == 2)
}

/// The `shard` values of the series of `name` in a scrape, whatever the contract lists.
fn shards_of(text: &str, name: &str) -> BTreeSet<String> {
    text.lines()
        .filter(|l| l.split(['{', ' ']).next() == Some(name))
        .flat_map(series_labels)
        .filter(|(k, _)| k == "shard")
        .map(|(_, v)| v)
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

/// `rustdrive_singleton_held` of a scrape, by task and shard (`task@shard`, or the task alone
/// for a catalog singleton).
fn held(text: &str) -> BTreeMap<String, u32> {
    text.lines()
        .filter(|l| l.starts_with("rustdrive_singleton_held{"))
        .filter_map(|l| {
            let labels: BTreeMap<String, String> = series_labels(l).into_iter().collect();
            let task = labels.get("task")?;
            let key = labels
                .get("shard")
                .map_or_else(|| task.clone(), |shard| format!("{task}@{shard}"));
            let (_, v) = l.rsplit_once(' ')?;
            Some((key, v.trim().parse().unwrap()))
        })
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

/// Decision T22's series, with the labels the dashboards and alerts read.
#[test]
fn the_contract_lists_the_phase_8_series_without_a_tenant_label() {
    let metrics = contract();
    let labels = |name: &str| {
        metrics
            .iter()
            .find(|m| m.name == name)
            .unwrap_or_else(|| panic!("{name} is not in the contract"))
            .labels
            .clone()
    };
    assert_eq!(labels("rustdrive_shard_ready"), ["shard"]);
    assert_eq!(labels("rustdrive_tenant_moves"), ["state"]);
    assert_eq!(
        labels("rustdrive_tenant_move_step_seconds"),
        ["step", "mode"]
    );
    assert_eq!(labels("rustdrive_tenant_fenced_seconds"), ["mode"]);
    assert_eq!(labels("rustdrive_routing_cache_requests_total"), ["result"]);
    for name in ["rustdrive_catalog_ready", "rustdrive_routing_retries_total"] {
        assert!(labels(name).is_empty(), "{name}");
    }
    for metric in &metrics {
        for label in &metric.labels {
            assert!(!TENANT_LABELS.contains(&label.as_str()), "{}", metric.name);
        }
    }
}

#[test]
fn shard_conditions_count_only_on_a_sharded_node_once_emitted() {
    let metric = |condition: Option<&str>| Metric {
        condition: condition.map(str::to_owned),
        ..Metric::default()
    };
    assert!(metric(None).required(false));
    let emitted = metric(Some("shards are configured"));
    assert!(emitted.required(true) && !emitted.required(false));
    let pending = metric(Some(
        "shards are configured (emitted once the owning phase-8 stream lands)",
    ));
    assert!(!pending.required(true));
    assert!(!metric(Some("hooks.endpoint is set")).required(true));
}

#[test]
fn series_labels_are_parsed_whatever_their_values() {
    let line = r#"rustdrive_http_requests_total{role="api",route="/v1/files/{fileId}",method="GET",status_class="2xx"} 3"#;
    let labels = series_labels(line);
    assert_eq!(labels.len(), 4, "{labels:?}");
    assert_eq!(labels[1], ("route".into(), "/v1/files/{fileId}".into()));
    let escaped = series_labels(r#"rustdrive_ready{dependency="a\"b,c",shard="s1"} 1"#);
    assert_eq!(
        escaped,
        [
            ("dependency".into(), "a\"b,c".into()),
            ("shard".into(), "s1".into())
        ]
    );
    assert_eq!(series_labels("rustdrive_sse_streams 0").len(), 0);
    assert_eq!(series_labels("rustdrive_sse_streams{} 0").len(), 0);
}

#[test]
fn shard_series_are_grouped_by_metric() {
    let text = "rustdrive_shard_ready{shard=\"s0\"} 1\nrustdrive_shard_ready{shard=\"s1\"} 0\n\
                rustdrive_gc_candidates 0\n";
    let shards = shards_by_metric(text);
    assert_eq!(shards.len(), 1, "{shards:?}");
    assert_eq!(
        shards["rustdrive_shard_ready"],
        ["s0", "s1"].map(str::to_owned).into()
    );
}

#[test]
fn the_pinned_t22_series_are_in_the_contract() {
    let names: BTreeSet<String> = contract().into_iter().map(|m| m.name).collect();
    for name in SHARD_LABELLED {
        assert!(names.contains(name), "{name} is not in the contract");
    }
}

#[test]
fn shards_of_reads_one_metric_whatever_its_contract_labels() {
    let text = "rustdrive_db_pool_connections{pool=\"primary\",state=\"idle\",shard=\"s0\"} 2\n\
                rustdrive_db_pool_connections{pool=\"primary\",state=\"idle\",shard=\"s1\"} 2\n\
                rustdrive_db_pool_connections_other{shard=\"s2\"} 1\n\
                rustdrive_jobs_ready{kind=\"a\"} 0\n";
    assert_eq!(
        shards_of(text, "rustdrive_db_pool_connections"),
        ["s0", "s1"].map(str::to_owned).into()
    );
    assert!(shards_of(text, "rustdrive_jobs_ready").is_empty());
}

#[test]
fn an_unlisted_or_tenant_label_fails_the_scrape_check() {
    assert_labels_in_contract(
        "rustdrive_jobs_ready{kind=\"trash.purge\"} 0\n\
         rustdrive_tenant_move_step_seconds_bucket{step=\"copying\",mode=\"fenced\",le=\"60\"} 1\n",
    );
    for bad in [
        "rustdrive_jobs_ready{kind=\"a\",colour=\"b\"} 0\n",
        "rustdrive_routing_retries_total{tenant=\"t\"} 1\n",
    ] {
        let caught = std::panic::catch_unwind(|| assert_labels_in_contract(bad));
        assert!(caught.is_err(), "{bad}");
    }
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
    assert_labels_in_contract(&text);
}

/// The scrape of an `api,worker` node configured with shards `s0` and `s1` (two databases, the
/// catalog in `s0`'s; with `replicas`, each shard its own database as its replica) after one
/// read; `None` without the test services.
async fn two_shard_scrape(replicas: bool) -> Option<String> {
    let mut env = Env::new().await?;
    let admin = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").unwrap();
    let s1 = TestDatabase::new(&admin);
    let s0 = env.cluster.database_url().to_owned();
    env.cluster.set("RUSTDRIVE_DATABASE__URL", &s1.url);
    let migrate = env.cluster.run(&["migrate"]);
    assert!(migrate.status.success(), "migrate s1: {migrate:?}");
    env.cluster.unset("RUSTDRIVE_DATABASE__URL");
    for (shard, url) in [("S0", s0.as_str()), ("S1", s1.url.as_str())] {
        env.cluster
            .set(&format!("RUSTDRIVE_DATABASE__SHARDS__{shard}__URL"), url);
        if replicas {
            env.cluster.set(
                &format!("RUSTDRIVE_DATABASE__SHARDS__{shard}__REPLICA_URL"),
                url,
            );
        }
    }
    // Registers both shards in the catalog, where placement picks a new tenant's shard.
    let init = env.cluster.run(&["admin", "catalog", "init"]);
    assert!(init.status.success(), "catalog init: {init:?}");

    let node = env.cluster.start("api,worker").await;
    env.client(&node)
        .list_drives(&PageQuery::default())
        .await
        .unwrap();
    // Some series appear only after a task's first tick (`rustdrive_tenant_moves` once the node
    // holds `tenants.mover`), and a per-shard series only after that shard's first probe
    // (`rustdrive_shard_ready{shard="s1"}` can trail s0's): scrape until every expected series
    // is there for both shards, or 30 s have passed.
    let expected = expected_for(&["api", "worker"], true);
    let start = Instant::now();
    let text = loop {
        let text = node.scrape().await;
        let complete = expected.is_subset(&exposed(&text)) && every_shard_seen(&text);
        if complete || start.elapsed() > Duration::from_secs(30) {
            break text;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    drop(node);
    drop(s1);
    Some(text)
}

/// Phase 8 (T22): a node configured with shards `s0` and `s1` exposes every phase-8 series its
/// owner stream emits, one series per shard of every contract metric with a `shard` label, and
/// no label outside the contract. The pinned T22 set is checked by the ignored test below.
#[tokio::test(flavor = "multi_thread")]
async fn a_two_shard_api_worker_node_exposes_the_phase_8_series_per_shard() {
    let Some(text) = two_shard_scrape(false).await else {
        return;
    };
    let missing: Vec<_> = expected_for(&["api", "worker"], true)
        .difference(&exposed(&text))
        .cloned()
        .collect();
    assert!(missing.is_empty(), "missing {missing:?} in\n{text}");
    assert_labels_in_contract(&text);
    let both: BTreeSet<String> = ["s0", "s1"].map(str::to_owned).into();
    for (name, shards) in shards_by_metric(&text) {
        assert_eq!(shards, both, "{name} needs one series per shard in\n{text}");
    }
}

/// Phase 8 (T22, spec scenario "Shard label on pool metrics"): the pinned series carry one
/// series per shard, whatever the contract says; the contract side of the same list is checked
/// by `scripts/test_check_metrics_contract.py`.
#[tokio::test(flavor = "multi_thread")]
async fn a_two_shard_node_labels_every_t22_series_per_shard() {
    let Some(text) = two_shard_scrape(true).await else {
        return;
    };
    let both: BTreeSet<String> = ["s0", "s1"].map(str::to_owned).into();
    let wrong: Vec<_> = SHARD_LABELLED
        .iter()
        .map(|name| (name, shards_of(&text, name)))
        .filter(|(_, shards)| *shards != both)
        .collect();
    assert!(
        wrong.is_empty(),
        "need series for s0 and s1: {wrong:?} in\n{text}"
    );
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
        if settled && sums.contains_key(&"audit.writer@s0".to_owned()) {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "holders per task never settled at one: {sums:?}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

// ---------------------------------------------------------------------------------------------
// Phase 9: online tenant moves (decision L18, tasks 6.1 and 6.2)
// ---------------------------------------------------------------------------------------------

/// Decision L18's series and their contract labels. `shard` is the move's source shard (each
/// shard's own for the janitors' orphans); the others are counts across moves.
const L18: [(&str, &[&str]); 8] = [
    ("rustdrive_tenant_move_replication_lag_bytes", &["shard"]),
    ("rustdrive_tenant_move_replication_lag_seconds", &["shard"]),
    ("rustdrive_tenant_move_retained_wal_bytes", &["shard"]),
    ("rustdrive_tenant_move_sync_tables", &["state"]),
    (
        "rustdrive_tenant_move_apply_errors_total",
        &["shard", "kind"],
    ),
    ("rustdrive_tenant_move_fence_attempts_total", &["result"]),
    ("rustdrive_tenant_move_orphaned_objects", &["shard", "kind"]),
    ("rustdrive_tenant_move_post_verify_total", &["result"]),
];

/// The L18 series the replicator reports from a running move's progress.
const PROGRESS: [&str; 5] = [
    "rustdrive_tenant_move_replication_lag_bytes",
    "rustdrive_tenant_move_replication_lag_seconds",
    "rustdrive_tenant_move_retained_wal_bytes",
    "rustdrive_tenant_move_sync_tables",
    "rustdrive_tenant_move_apply_errors_total",
];

#[test]
fn the_contract_lists_the_l18_series_for_workers_without_a_tenant_label() {
    let metrics = contract();
    for (name, labels) in L18 {
        let metric = metrics
            .iter()
            .find(|m| m.name == name)
            .unwrap_or_else(|| panic!("{name} is not in the contract"));
        assert_eq!(metric.labels, labels, "{name}");
        assert_eq!(metric.roles, ["worker"], "{name}");
        // Emitted while a move runs (or once the janitor ticks): never required of an idle node.
        assert!(!metric.required(true), "{name} is conditional");
    }
}

#[test]
fn an_l18_series_without_its_shard_is_caught() {
    let scrape = Scrape::default().with(
        "rustdrive_tenant_move_replication_lag_bytes{shard=\"s0\"} 0\n\
         rustdrive_tenant_move_sync_tables{state=\"ready\"} 3\n\
         rustdrive_jobs_ready{kind=\"a\"} 0\n",
    );
    assert!(scrape.unsharded().is_empty(), "{scrape:?}");
    assert_eq!(scrape.names.len(), 2, "only L18 series: {scrape:?}");
    let scrape = scrape.with("rustdrive_tenant_move_retained_wal_bytes 7\n");
    assert_eq!(
        scrape.unsharded(),
        ["rustdrive_tenant_move_retained_wal_bytes 7"]
    );
}

/// The L18 series seen across scrapes of a node.
#[derive(Debug, Default)]
struct Scrape {
    /// Names of the L18 metrics seen.
    names: BTreeSet<String>,
    /// Every L18 series line seen.
    lines: BTreeSet<String>,
}

impl Scrape {
    /// Adds the L18 series of `text`, after checking every label of its contract series.
    fn with(mut self, text: &str) -> Self {
        assert_labels_in_contract(text);
        for line in text.lines() {
            let name = line.split(['{', ' ']).next().unwrap_or_default();
            if L18.iter().any(|(l18, _)| *l18 == name) {
                self.names.insert(name.to_owned());
                self.lines.insert(line.to_owned());
            }
        }
        self
    }

    /// The series without a `shard` label of the metrics whose contract labels include it.
    fn unsharded(&self) -> Vec<String> {
        let sharded = |name: &str| {
            L18.iter()
                .any(|(l18, labels)| *l18 == name && labels.contains(&"shard"))
        };
        self.lines
            .iter()
            .filter(|line| sharded(line.split(['{', ' ']).next().unwrap_or_default()))
            .filter(|line| !series_labels(line).iter().any(|(k, _)| k == "shard"))
            .cloned()
            .collect()
    }
}

/// The logical pair of `scripts/pg_logical_pair.sh` (`up`, then `env`).
struct Pair {
    publisher_url: String,
    subscriber_url: String,
    /// The publisher as the subscriber server reaches it, `key=value` without `dbname`.
    conninfo: String,
}

impl Pair {
    fn from_env() -> Option<Self> {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        Some(Self {
            publisher_url: var("RUSTDRIVE_LOGICAL_PUBLISHER_URL")?,
            subscriber_url: var("RUSTDRIVE_LOGICAL_SUBSCRIBER_URL")?,
            conninfo: var("RUSTDRIVE_LOGICAL_PUBLISHER_CONNINFO")?,
        })
    }

    /// `database` on the publisher as the replication role, as the subscriber server reaches it.
    fn replication_url(&self, database: &str) -> String {
        let field = |key: &str| {
            self.conninfo
                .split_whitespace()
                .find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='))
                .unwrap_or_default()
        };
        let (host, port) = (field("host"), field("port"));
        format!("postgres://{ROLE}:{ROLE}@{host}:{port}/{database}?sslmode=disable")
    }
}

/// The replication role of L12 (its name is its password here), created on the publisher
/// server as `replication_janitor.rs` creates it, with its grants in `db`.
const ROLE: &str = "rustdrive_replication";

async fn grant_replication(db: &Database) {
    let role = format!(
        "DO $$ BEGIN
             IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '{ROLE}') THEN
                 CREATE ROLE {ROLE} LOGIN REPLICATION PASSWORD '{ROLE}';
             END IF;
         END $$;
         ALTER ROLE {ROLE} LOGIN REPLICATION NOSUPERUSER PASSWORD '{ROLE}';
         SELECT rustdrive_grant_replication();"
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(role))
        .execute(db.pool())
        .await
        .unwrap();
}

/// The installation the test shards claim (T13: a worker refuses a shard database that does
/// not claim its shard ID).
const INSTALLATION: Uuid = Uuid::from_u128(0x9_0018);

/// Shard `s0` (and the catalog) on the publisher, `s1` on the subscriber, both migrated,
/// registered and claimed, the replication role granted on `s0`, and tenant `org-l18`
/// provisioned and placed on `s0`.
struct OnlineShards {
    // Dropped last: the pools close first.
    _s1_db: TestDatabase,
    _s0_db: TestDatabase,
    urls: [String; 2],
    s0: Database,
    catalog: CatalogDb,
    admin: RequestContext,
}

impl OnlineShards {
    async fn new(pair: &Pair) -> Self {
        let s0_db = TestDatabase::new(&pair.publisher_url);
        let s1_db = TestDatabase::new(&pair.subscriber_url);
        let connect = |url: &str| {
            let settings = DbSettings {
                url: url.to_owned(),
                max_connections: 4,
            };
            Database::connect_lazy(&settings).unwrap()
        };
        let (s0, s1) = (connect(&s0_db.url), connect(&s1_db.url));
        let catalog = CatalogDb::connect_lazy(&DbSettings {
            url: s0_db.url.clone(),
            max_connections: 2,
        })
        .unwrap();
        catalog.migrate().await.unwrap();
        let directory = PgTenantDirectory::new(&catalog, Arc::new(UuidV7Ids));
        for (id, db) in [("s0", &s0), ("s1", &s1)] {
            db.migrate().await.unwrap();
            let shard = ShardId::parse(id).unwrap();
            directory.register_shard(&Shard::open(shard)).await.unwrap();
            sqlx::query("SELECT rustdrive_claim_shard_identity($1, $2)")
                .bind(id)
                .bind(INSTALLATION)
                .execute(db.pool())
                .await
                .unwrap();
        }
        grant_replication(&s0).await;
        let admin = provision(&s0, "org-l18").await;
        Self {
            urls: [s0_db.url.clone(), s1_db.url.clone()],
            _s0_db: s0_db,
            _s1_db: s1_db,
            s0,
            catalog,
            admin,
        }
    }

    /// Records an online move of the tenant to `s1`, for a worker's `tenants.mover` to run.
    async fn record_move(&self) -> MoveId {
        let new = NewMove {
            id: MoveId(Uuid::now_v7()),
            tenant: self.admin.tenant,
            from: ShardId::single(),
            to: ShardId::parse("s1").unwrap(),
            from_epoch: PlacementEpoch::FIRST,
            mode: MoveMode::Online,
            verify_mode: VerifyMode::Incremental,
            force: false,
            estimate_seconds: 0,
            started_by: "metrics-contract".into(),
        };
        PgMoveStore::new(&self.catalog).create(&new).await.unwrap();
        new.id
    }

    /// The step of move `id`.
    async fn step(&self, id: MoveId) -> String {
        sqlx::query_scalar("SELECT step FROM rustdrive_catalog.tenant_moves WHERE id = $1")
            .bind(id.0)
            .fetch_one(self.s0.pool())
            .await
            .unwrap()
    }

    /// A `serve --role worker` process serving both shards, able to run online moves out of
    /// `s0`. No blob store is reachable: a move never calls one.
    fn worker(&self, pair: &Pair, dir: &std::path::Path) -> Worker {
        let key = dir.join("master.key");
        std::fs::write(&key, format!("{}\n", "ab".repeat(32))).unwrap();
        let owner_only = std::os::unix::fs::PermissionsExt::from_mode(0o600);
        std::fs::set_permissions(&key, owner_only).unwrap();
        let (_, s0_name) = self.urls[0].rsplit_once('/').unwrap();
        let metrics = format!("127.0.0.1:{}", free_port());
        let child = Command::new(env!("CARGO_BIN_EXE_rustdrive"))
            .args(["serve", "--role", "worker"])
            .env_clear()
            .env("RUSTDRIVE_DATABASE__SHARDS__S0__URL", &self.urls[0])
            .env("RUSTDRIVE_DATABASE__SHARDS__S1__URL", &self.urls[1])
            .env(
                "RUSTDRIVE_DATABASE__SHARDS__S0__REPLICATION_URL",
                pair.replication_url(s0_name),
            )
            .env("RUSTDRIVE_MOVE__ONLINE__ALLOW_INSECURE_TRANSPORT", "true")
            .env("RUSTDRIVE_BLOB__ENDPOINT", "http://127.0.0.1:9")
            .env("RUSTDRIVE_BLOB__ALLOW_HTTP", "true")
            .env("RUSTDRIVE_BLOB__ACCESS_KEY_ID", "test")
            .env("RUSTDRIVE_BLOB__SECRET_ACCESS_KEY", "test-secret")
            .env("RUSTDRIVE_KMS__LOCAL_KEY_FILE", &key)
            .env("RUSTDRIVE_SHUTDOWN__READINESS_GRACE_SECONDS", "0")
            .env("RUSTDRIVE_OBSERVABILITY__METRICS_ADDR", &metrics)
            .env("RUSTDRIVE_LOG__LEVEL", "warn")
            .stdout(Stdio::null())
            .spawn()
            .expect("spawn rustdrive");
        Worker { child, metrics }
    }
}

/// A worker process, killed when dropped.
struct Worker {
    child: Child,
    metrics: String,
}

impl Worker {
    /// Its `/metrics` page, or `None` while it does not answer yet.
    async fn scrape(&self) -> Option<String> {
        let response = reqwest::get(format!("http://{}/metrics", self.metrics))
            .await
            .ok()?;
        response.error_for_status().ok()?.text().await.ok()
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Every port over `db`, with the fake blob store and KMS. With `gate`, every transaction
/// enters the shard's tenant gate, as a routed request's does (`wiring::GatedPorts`): a fence
/// refuses its writes as `tenant_moving` and the departed source refuses them after cut-over.
fn services(db: &Database, gate: Option<(TenantId, PlacementEpoch)>) -> Services {
    let kms = Arc::new(FakeKms);
    let uow = match gate {
        Some((tenant, epoch)) => PgUnitOfWork::new(db).for_tenant(tenant, epoch),
        None => Arc::new(PgUnitOfWork::new(db)),
    };
    Services {
        uow: uow.clone(),
        authz: Arc::new(PgAuthz::new(db)),
        blobs: Arc::new(FakeBlobStore::default()),
        keys: ContentKeys::new(kms.clone()),
        kms,
        audit: Arc::new(PgAuditLog::new(db)),
        hooks: Arc::new(FakeHooks::default()),
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidV7Ids),
        relationships: Relationships::without_graph(uow.clone()),
        rate_limiter: Arc::new(PgRateLimiter::new(db)),
        routes: rustdrive_application::tenancy::RoutingKeys::local(),
        search: Arc::new(PgSearchIndex::over(uow)),
        schemas: Arc::new(JsonSchemaValidator::new()),
        settings: Settings::default(),
    }
}

/// Provisions `org` on `db` (shard `s0`, the catalog's database) and places it there; returns
/// its admin's context.
async fn provision(db: &Database, org: &str) -> RequestContext {
    let services = services(db, None);
    let provisioner = Provisioner::new(&services, KmsKeyId("test-master".into()));
    let roles = BTreeSet::from([Role::Admin]);
    let caller = Caller {
        org: OrgId::new(org),
        subject: SubjectId::new("root"),
        roles: roles.clone(),
    };
    let tenant = provisioner.resolve(&caller).await.unwrap();
    sqlx::query(
        "INSERT INTO rustdrive_catalog.tenant_placements
             (tenant_id, org_id, short_id, shard_id, state)
         SELECT id, org_id, short_id, 's0', 'active' FROM tenants WHERE id = $1",
    )
    .bind(tenant.as_uuid())
    .execute(db.pool())
    .await
    .unwrap();
    RequestContext {
        install_permissions: std::collections::BTreeSet::new(),
        tenant,
        subject: SubjectId::new("root"),
        permissions: permissions_for(&roles),
        roles,
        scopes: Scope::ALL.into_iter().collect(),
        request_id: None,
    }
}

/// What the gated writer did while the move ran.
#[derive(Debug, Default)]
struct Writes {
    /// Folders created before the first `tenant_moving` refusal.
    before_fence: usize,
    /// Folders created in all.
    total: usize,
    /// Writes refused as `tenant_moving`.
    fenced: usize,
    /// The error the writer stopped on; `None` when `stop` ended it.
    stopped_on: Option<AppError>,
}

/// Creates a folder every 50 ms until `stop`, or until a write fails otherwise than with a
/// fence's `tenant_moving` (which is waited out): after cut-over, the departed source's
/// `tenant_not_here`.
async fn write_until(services: Services, ctx: RequestContext, stop: Arc<AtomicBool>) -> Writes {
    let parent = list_drives(&services, &ctx).await.unwrap()[0].drive.root;
    let mut writes = Writes::default();
    while !stop.load(Ordering::Acquire) {
        let cmd = CreateFolder {
            parent,
            name: format!("during {}", writes.total + writes.fenced + 1),
        };
        match create_folder(&services, &ctx, cmd).await {
            Ok(_) => {
                writes.total += 1;
                if writes.fenced == 0 {
                    writes.before_fence += 1;
                }
            }
            Err(err) if err.is(ErrorCode::TenantMoving) => writes.fenced += 1,
            Err(err) => {
                writes.stopped_on = Some(err);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    writes
}

/// Scrapes `worker` every 200 ms until move `id` rests with every L18 series seen (or ends
/// otherwise, or 3 minutes pass): the series seen before it rested, all series seen, and the
/// step it ended in.
async fn scrape_move(
    shards: &OnlineShards,
    worker: &Worker,
    id: MoveId,
) -> (Scrape, Scrape, String) {
    let (mut running, mut all) = (Scrape::default(), Scrape::default());
    let start = Instant::now();
    loop {
        let before = shards.step(id).await;
        let scraped = worker.scrape().await;
        let step = shards.step(id).await;
        let rested = |step: &str| matches!(step, "cleanup_pending" | "done");
        if let Some(text) = scraped {
            // A scrape counts as running only if the move had not rested on either side of it.
            if !rested(&before) && !rested(&step) {
                running = running.with(&text);
            }
            all = all.with(&text);
        }
        let rested = rested(&step);
        let complete = L18.iter().all(|(name, _)| all.names.contains(*name));
        let ended = (rested && complete) || step == "aborted";
        if ended || start.elapsed() > Duration::from_mins(3) {
            return (running, all, step);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// The tenant wrote through the gate while its move ran, and the writer stopped only on the
/// departed source's refusal (or the stop flag), not on some other error.
fn assert_tenant_wrote(writes: &Writes) {
    assert!(
        writes.before_fence > 0,
        "no write before the fence: {writes:?}"
    );
    let refused = writes
        .stopped_on
        .as_ref()
        .is_none_or(|err| err.is(ErrorCode::TenantNotHere));
    assert!(refused, "the writer stopped on {:?}", writes.stopped_on);
}

/// Phase 9 (L18, task 6.2): a worker running an online move of a writing tenant (through the
/// tenant gate) exposes every L18 series: the replication gauges and the error counter while
/// the move runs, the fence, pass-3 and orphan series by the time it rests. Each series of a
/// metric whose contract labels include `shard` carries one (`s0`, the source, for the move's;
/// each shard's own for the janitors'); every label is in the contract and none names a
/// tenant. The phase-8 histograms count the online move with `mode="online"`. Needs the logical
/// pair (`scripts/pg_logical_pair.sh up`, then `env`); skipped without it, and
/// `.github/workflows/online-move.yml` requires it.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_running_an_online_move_exposes_every_l18_series_per_shard() {
    let Some(pair) = Pair::from_env() else {
        eprintln!("skipping: the RUSTDRIVE_LOGICAL_* variables are unset");
        return;
    };
    let shards = OnlineShards::new(&pair).await;
    let dir = tempfile::tempdir().unwrap();
    let worker = shards.worker(&pair, dir.path());
    let stop = Arc::new(AtomicBool::new(false));
    let ctx = shards.admin.clone();
    let gated = services(&shards.s0, Some((ctx.tenant, PlacementEpoch::FIRST)));
    let writer = tokio::spawn(write_until(gated, ctx, stop.clone()));
    let id = shards.record_move().await;

    let (running, all, ended) = scrape_move(&shards, &worker, id).await;
    stop.store(true, Ordering::Release);
    let wrote = writer.await.unwrap();
    let text = worker.scrape().await.unwrap_or_default();
    drop(worker);

    assert_eq!(ended, "cleanup_pending", "the move ended in {ended}");
    assert_tenant_wrote(&wrote);
    let missing: Vec<_> = PROGRESS
        .iter()
        .filter(|name| !running.names.contains(**name))
        .collect();
    assert!(
        missing.is_empty(),
        "missing while the move ran: {missing:?}"
    );
    let missing: Vec<_> = L18
        .iter()
        .map(|(name, _)| name)
        .filter(|name| !all.names.contains(**name))
        .collect();
    assert!(missing.is_empty(), "missing {missing:?} in\n{text}");
    assert!(
        all.unsharded().is_empty(),
        "need a shard: {:?}",
        all.unsharded()
    );
    assert_eq!(
        shards_of(&text, "rustdrive_tenant_move_replication_lag_bytes"),
        BTreeSet::from(["s0".to_owned()]),
        "labelled with the source shard"
    );
    assert_eq!(
        shards_of(&text, "rustdrive_tenant_move_orphaned_objects"),
        ["s0", "s1"].map(str::to_owned).into(),
        "one janitor per shard"
    );
    for series in [
        "rustdrive_tenant_fenced_seconds_count{mode=\"online\"}",
        "rustdrive_tenant_move_fence_attempts_total{result=\"cut_over\"}",
    ] {
        let counted = value(&text, series).is_some_and(|v| v >= 1.0);
        assert!(counted, "{series} in\n{text}");
    }
    let online_steps = text
        .lines()
        .filter(|l| l.starts_with("rustdrive_tenant_move_step_seconds_count{"))
        .any(|l| l.contains("mode=\"online\""));
    assert!(online_steps, "online steps are timed in\n{text}");
}
