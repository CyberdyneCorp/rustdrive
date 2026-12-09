//! One trace across roles (phase 7, task 3.2): a real `rustdrive serve --role api,worker` node
//! exports to an in-test OTLP/HTTP collector, and the hooks role is an in-test stand-in that
//! records the `Run` frame. One upload with a post-commit hook bound must give one trace that
//! links the upload request, its commit, the `hook.post_commit` job and the hook run, whose
//! `traceparent` reaches the hooks role. A `traceparent` sent by a client that is not a trusted
//! proxy is ignored.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (and `psql`) and `RUSTDRIVE_CONFORMANCE_ENDPOINT` (an S3
//! store with the dev credentials); skipped when either is unset, unless
//! `RUSTDRIVE_REQUIRE_DATABASE` or `RUSTDRIVE_REQUIRE_CONFORMANCE` is set.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::fmt::Write as _;
use std::net::TcpListener as StdListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Bytes;
use axum::routing::post;
use futures::{SinkExt, StreamExt};
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use prost::Message;
use rustdrive_client::Client;
use rustdrive_client::types::PageQuery;
use rustdrive_client::types::drives::DriveKind;
use rustdrive_client::types::hooks::{
    CreateHookBindingRequest, HookBindingFilter, HookBindingTrigger, UploadHookQuery,
};
use rustdrive_hooks_protocol::{CallerMessage, WireOutcome, WireReport, WorkerMessage, worker};
use uuid::Uuid;

use support::issuer::TestIssuer;
use support::node::{Cluster, TestDatabase};

const HOOKS_TOKEN: &str = "telemetry-trace-hooks-token-0123456789";
const REQUIRE: [&str; 2] = [
    "RUSTDRIVE_REQUIRE_DATABASE",
    "RUSTDRIVE_REQUIRE_CONFORMANCE",
];

fn backing_services() -> Option<(String, String)> {
    let (Ok(db), Ok(s3)) = (
        std::env::var("RUSTDRIVE_TEST_DATABASE_URL"),
        std::env::var("RUSTDRIVE_CONFORMANCE_ENDPOINT"),
    ) else {
        let required: Vec<&str> = REQUIRE
            .into_iter()
            .filter(|name| std::env::var_os(name).is_some())
            .collect();
        assert!(
            required.is_empty(),
            "{required:?} set but the services are not"
        );
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL or RUSTDRIVE_CONFORMANCE_ENDPOINT unset");
        return None;
    };
    Some((db, s3))
}

/// An exported span, as the collector received it.
#[derive(Debug, Clone)]
struct Span {
    name: String,
    trace: String,
    id: String,
    parent: String,
}

/// An OTLP/HTTP collector on `/v1/traces` keeping every span.
#[derive(Clone, Default)]
struct Collector(Arc<Mutex<Vec<Span>>>);

impl Collector {
    async fn start(&self) -> String {
        let spans = self.clone();
        let app = Router::new().route(
            "/v1/traces",
            post(move |body: Bytes| async move {
                let request = ExportTraceServiceRequest::decode(body).unwrap();
                spans.0.lock().unwrap().extend(flatten(request));
                ""
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        url
    }

    fn spans(&self) -> Vec<Span> {
        self.0.lock().unwrap().clone()
    }

    /// Waits until a span named `name` has arrived; it and every span so far.
    async fn wait_for(&self, name: &str) -> (Span, Vec<Span>) {
        let start = Instant::now();
        loop {
            let spans = self.spans();
            if let Some(span) = spans.iter().find(|s| s.name == name) {
                return (span.clone(), spans);
            }
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "no `{name}` span exported; got {spans:#?}"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

fn flatten(request: ExportTraceServiceRequest) -> Vec<Span> {
    let spans = request
        .resource_spans
        .into_iter()
        .flat_map(|r| r.scope_spans)
        .flat_map(|s| s.spans);
    spans
        .map(|s| Span {
            name: s.name,
            trace: hex(&s.trace_id),
            id: hex(&s.span_id),
            parent: hex(&s.parent_span_id),
        })
        .collect()
}

/// A hooks role that validates any component and completes every run, recording each run's
/// `traceparent`.
async fn hooks_role(runs: Arc<Mutex<Vec<Option<String>>>>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let runs = runs.clone();
            tokio::spawn(async move { serve_hooks_connection(stream, &runs).await });
        }
    });
    addr
}

async fn serve_hooks_connection(stream: tokio::net::TcpStream, runs: &Mutex<Vec<Option<String>>>) {
    let mut conn = worker(stream);
    let Some(Ok(CallerMessage::Hello { .. })) = conn.next().await else {
        return;
    };
    let answer = match conn.next().await {
        Some(Ok(CallerMessage::Validate { size })) => {
            let mut received = 0;
            while received < size {
                let Some(Ok(CallerMessage::ComponentPart { data })) = conn.next().await else {
                    return;
                };
                received += data.len() as u64;
            }
            WorkerMessage::Validated {
                world: "upload-hook".into(),
                version: "0.1.0".into(),
            }
        }
        Some(Ok(CallerMessage::Run { traceparent, .. })) => {
            runs.lock().unwrap().push(traceparent);
            WorkerMessage::Done {
                report: WireReport::ended(WireOutcome::Completed),
            }
        }
        _ => return,
    };
    let _ = conn.send(answer).await;
}

async fn personal_root(client: &Client) -> Uuid {
    let drives = client.list_drives(&PageQuery::default()).await.unwrap();
    let personal = drives.drives.iter().find(|d| d.kind == DriveKind::Personal);
    personal.expect("a personal drive").root_id
}

async fn bind_post_commit_hook(admin: &Client) {
    let query = UploadHookQuery {
        name: "traced".into(),
    };
    let component = admin
        .upload_hook_component(&query, b"\0asm-not-really".to_vec())
        .await
        .unwrap();
    let binding = CreateHookBindingRequest {
        component_id: component.id,
        trigger: HookBindingTrigger::PostCommit,
        filter: HookBindingFilter::default(),
        priority: 0,
        enabled: true,
        fail_open: false,
    };
    admin.create_hook_binding(&binding).await.unwrap();
}

/// The one span named `name` in `trace`.
fn named<'a>(spans: &'a [Span], trace: &str, name: &str) -> &'a Span {
    let found: Vec<&Span> = spans
        .iter()
        .filter(|s| s.trace == trace && s.name == name)
        .collect();
    assert_eq!(found.len(), 1, "one `{name}` in trace {trace}: {spans:#?}");
    found[0]
}

#[tokio::test(flavor = "multi_thread")]
async fn one_trace_links_the_upload_its_commit_its_job_and_its_hook_run() {
    let Some((admin_url, s3)) = backing_services() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let issuer = TestIssuer::start(StdListener::bind("127.0.0.1:0").unwrap());
    let collector = Collector::default();
    let runs = Arc::new(Mutex::new(Vec::new()));
    let mut cluster =
        Cluster::new(TestDatabase::new(&admin_url), &s3, &issuer.url, dir.path()).await;
    cluster.set(
        "RUSTDRIVE_OBSERVABILITY__OTLP_ENDPOINT",
        &collector.start().await,
    );
    cluster.set("RUSTDRIVE_OBSERVABILITY__TRACE_SAMPLE_RATIO", "1");
    cluster.set("RUSTDRIVE_HOOKS__ENDPOINT", &hooks_role(runs.clone()).await);
    cluster.set("RUSTDRIVE_HOOKS__TOKEN", HOOKS_TOKEN);
    cluster.set("RUSTDRIVE_JOBS__POLL_INTERVAL_MS", "100");
    let node = cluster.start("api,worker").await;
    let org = format!("org-{}", Uuid::now_v7());
    let token = issuer.admin_token("admin", &org, Duration::from_secs(600));
    let admin = Client::new(&node.url()).unwrap().with_token(token.clone());
    bind_post_commit_hook(&admin).await;

    // A client's own trace context is not believed: the node is behind no trusted proxy.
    let forged = "00-0000000000000000000000000000f0f0-00000000000000f0-01";
    let root = personal_root(&admin).await;
    let uploaded = reqwest::Client::new()
        .post(format!("{}/v1/files", node.url()))
        .query(&[
            ("uploadType", "media"),
            ("parentId", &root.to_string()),
            ("name", "traced.txt"),
        ])
        .bearer_auth(&token)
        .header("traceparent", forged)
        .header("content-type", "text/plain")
        .body("hello trace")
        .send()
        .await
        .unwrap();
    assert_eq!(uploaded.status(), reqwest::StatusCode::CREATED);

    let (hook_run, spans) = collector.wait_for("hook.run").await;
    let trace = hook_run.trace.clone();
    assert_ne!(
        trace, "0000000000000000000000000000f0f0",
        "a forged parent was joined"
    );
    let request = named(&spans, &trace, "POST /v1/files");
    assert!(
        request.parent.is_empty(),
        "the request is the root: {request:?}"
    );
    let commit = spans
        .iter()
        .find(|s| s.trace == trace && s.name == "db.commit" && s.parent == request.id);
    assert!(commit.is_some(), "the commit is in the trace: {spans:#?}");
    let job = named(&spans, &trace, "job hook.post_commit");
    assert_eq!(job.parent, request.id, "the job continues the request");
    assert_eq!(hook_run.parent, job.id, "the hook run is the job's");

    let runs = runs.lock().unwrap().clone();
    let sent = runs
        .last()
        .cloned()
        .flatten()
        .expect("the run frame's traceparent");
    assert_eq!(sent, format!("00-{trace}-{}-01", hook_run.id));
}
