//! Readiness on the observability listener for every role (phase 7, task 3.1 and 1.7;
//! decision S10): each role's named dependency checks, the phase-6 IPFS rule on workers, and
//! 503 from the stop signal on.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (and `psql`) and `RUSTDRIVE_CONFORMANCE_ENDPOINT` (an S3
//! store with the dev credentials); skipped when either is unset.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;
use support::issuer::TestIssuer;
use support::node::{Cluster, Node, TestDatabase, free_port};

const READY_WITHIN: Duration = Duration::from_secs(30);

/// A cluster whose nodes drain quickly; `issuer` is the identity provider's URL.
async fn cluster(dir: &std::path::Path, issuer: &str) -> Option<Cluster> {
    let (Ok(admin_url), Ok(s3)) = (
        std::env::var("RUSTDRIVE_TEST_DATABASE_URL"),
        std::env::var("RUSTDRIVE_CONFORMANCE_ENDPOINT"),
    ) else {
        for name in [
            "RUSTDRIVE_REQUIRE_DATABASE",
            "RUSTDRIVE_REQUIRE_CONFORMANCE",
        ] {
            assert!(
                std::env::var_os(name).is_none(),
                "{name} is set but the database or the object store is not"
            );
        }
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL or RUSTDRIVE_CONFORMANCE_ENDPOINT unset");
        return None;
    };
    let mut cluster = Cluster::new(TestDatabase::new(&admin_url), &s3, issuer, dir).await;
    cluster.set("RUSTDRIVE_SHUTDOWN__READINESS_GRACE_SECONDS", "3");
    cluster.set("RUSTDRIVE_SHUTDOWN__DRAIN_SECONDS", "10");
    Some(cluster)
}

fn failing(body: &str) -> Vec<String> {
    let body: Value = serde_json::from_str(body).unwrap();
    serde_json::from_value(body["failing"].clone()).unwrap_or_default()
}

async fn healthz(node: &Node) -> u16 {
    node.observe("/healthz").await.expect("healthz answers").0
}

/// A discovery document for the issuer at its own address, answering 503 while `down` is set:
/// an identity provider that is stopped, as far as the probe can tell.
fn switchable_issuer(down: Arc<AtomicBool>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let doc = serde_json::json!({ "issuer": url, "jwks_uri": format!("{url}/jwks") });
    listener.set_nonblocking(true).unwrap();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async move {
            let app = axum::Router::new().route(
                "/.well-known/openid-configuration",
                axum::routing::get(move || async move {
                    if down.load(Ordering::SeqCst) {
                        Err(axum::http::StatusCode::SERVICE_UNAVAILABLE)
                    } else {
                        Ok(axum::Json(doc))
                    }
                }),
            );
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(listener, app).await.unwrap();
        });
    });
    url
}

/// Waits up to [`READY_WITHIN`] for the node's scrape to list `series`.
async fn gauge_reads(node: &Node, series: &str) {
    let deadline = std::time::Instant::now() + READY_WITHIN;
    loop {
        let (_, metrics) = node.observe("/metrics").await.unwrap();
        if metrics.contains(series) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{series} not in\n{metrics}"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Task 3.1: an s3 node names `identity_provider` while the identity provider is down, and
/// stays alive; it is ready again once the provider is back.
#[tokio::test(flavor = "multi_thread")]
async fn an_s3_node_names_the_identity_provider_while_it_is_down() {
    let dir = tempfile::tempdir().unwrap();
    let down = Arc::new(AtomicBool::new(false));
    let issuer = switchable_issuer(down.clone());
    let Some(cluster) = cluster(dir.path(), &issuer).await else {
        return;
    };
    let s3 = format!("127.0.0.1:{}", free_port());
    let node = cluster.spawn("s3", &[("RUSTDRIVE_S3__LISTEN", s3)]);
    let body = node.readiness(200, READY_WITHIN).await;
    assert!(body.contains("\"identity_provider\":\"ok\""), "{body}");

    down.store(true, Ordering::SeqCst);
    let body = node.readiness(503, READY_WITHIN).await;
    assert_eq!(failing(&body), ["identity_provider"], "{body}");
    assert_eq!(healthz(&node).await, 200);
    // The 15 s background refresh may have started its probe before the provider went down and
    // record its stale 1 after the 503 above; the next probe records the 0.
    gauge_reads(&node, "rustdrive_ready{dependency=\"identity_provider\"} 0").await;

    down.store(false, Ordering::SeqCst);
    node.readiness(200, READY_WITHIN).await;
}

/// Task 3.1 with phase 6's rule (decision C7): a worker in `sidecar` mode answers 503 naming
/// `ipfs` while a second sidecar worker heartbeats, and is ready again once that one stopped.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_sidecar_worker_makes_workers_unready_naming_ipfs() {
    let dir = tempfile::tempdir().unwrap();
    let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
    let Some(mut cluster) = cluster(dir.path(), &issuer.url).await else {
        return;
    };
    cluster.set("RUSTDRIVE_IPFS__MODE", "sidecar");
    cluster.set("RUSTDRIVE_IPFS__RPC_URL", "http://127.0.0.1:1");
    let first = cluster.spawn("worker", &[("HOSTNAME", "host-a".into())]);
    let body = first.readiness(200, READY_WITHIN).await;
    assert!(body.contains("\"ipfs\":\"ok\""), "{body}");
    assert!(body.contains("\"kms\":\"ok\""), "{body}");

    let mut second = cluster.spawn("worker", &[("HOSTNAME", "host-b".into())]);
    let body = first.readiness(503, READY_WITHIN).await;
    assert_eq!(failing(&body), ["ipfs"], "{body}");
    assert_eq!(healthz(&first).await, 200);
    let body = second.readiness(503, READY_WITHIN).await;
    assert_eq!(failing(&body), ["ipfs"], "{body}");

    // A clean stop removes the second worker's heartbeat.
    second.terminate();
    assert!(second.wait_exit().success());
    first.readiness(200, READY_WITHIN).await;
}

/// Task 1.7: every role, those without a listener of their own included, answers `/readyz`
/// on the observability listener, turns 503 (`draining`) at the stop signal while it keeps
/// serving for the grace period, and exits cleanly.
#[tokio::test(flavor = "multi_thread")]
async fn every_role_turns_unready_at_the_stop_signal() {
    let dir = tempfile::tempdir().unwrap();
    let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
    let Some(cluster) = cluster(dir.path(), &issuer.url).await else {
        return;
    };
    let listen = || format!("127.0.0.1:{}", free_port());
    let mcp = listen();
    let roles: [(&str, Vec<(&str, String)>); 7] = [
        ("api", Vec::new()),
        ("worker", Vec::new()),
        ("s3", vec![("RUSTDRIVE_S3__LISTEN", listen())]),
        ("dav", vec![("RUSTDRIVE_DAV__LISTEN", listen())]),
        (
            "mcp",
            vec![
                ("RUSTDRIVE_MCP__RESOURCE_URL", format!("http://{mcp}/mcp")),
                ("RUSTDRIVE_MCP__LISTEN", mcp),
            ],
        ),
        (
            "sites",
            vec![
                ("RUSTDRIVE_SITES__DOMAIN", "sites.localhost".into()),
                ("RUSTDRIVE_SITES__LISTEN", listen()),
            ],
        ),
        (
            "hooks",
            vec![
                ("RUSTDRIVE_HOOKS__LISTEN", listen()),
                ("RUSTDRIVE_HOOKS__TOKEN", "t".repeat(32)),
            ],
        ),
    ];
    let nodes: Vec<(&str, Node)> = roles
        .iter()
        .map(|(role, env)| (*role, cluster.spawn(role, env)))
        .collect();
    for (role, node) in &nodes {
        let body = node.readiness(200, READY_WITHIN).await;
        assert!(body.contains("\"ready\""), "{role}: {body}");
    }
    // Within the 3 s grace: unready at once, still alive and serving.
    for (role, node) in &nodes {
        node.terminate();
        let body = node.readiness(503, Duration::from_secs(1)).await;
        assert!(body.contains("\"draining\""), "{role}: {body}");
        assert_eq!(healthz(node).await, 200, "{role} is alive while draining");
    }
    for (role, mut node) in nodes {
        assert!(node.wait_exit().success(), "{role} exits cleanly");
    }
}

/// Task 1.7, drain: past the grace period, while a request still drains, the observability
/// listener keeps answering `/readyz` with 503 (and `/metrics`) until the process exits.
#[tokio::test(flavor = "multi_thread")]
async fn readiness_stays_503_while_a_request_drains_past_the_grace() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let dir = tempfile::tempdir().unwrap();
    let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
    let Some(mut cluster) = cluster(dir.path(), &issuer.url).await else {
        return;
    };
    cluster.set("RUSTDRIVE_SHUTDOWN__READINESS_GRACE_SECONDS", "1");
    let mut node = cluster.spawn("api", &[]);
    node.readiness(200, READY_WITHIN).await;

    // A request whose body is still arriving: the api drains it.
    let token = issuer.member_token("drain-user", "org-drain", Duration::from_hours(1));
    let mut request = tokio::net::TcpStream::connect(("127.0.0.1", node.port))
        .await
        .unwrap();
    let head = format!(
        "POST /v1/access-keys HTTP/1.1\r\nhost: 127.0.0.1\r\nauthorization: Bearer {token}\r\n\
         content-type: application/json\r\ncontent-length: 64\r\n\r\n{{\"name\""
    );
    request.write_all(head.as_bytes()).await.unwrap();
    let mut answer = [0; 512];
    let read = tokio::time::timeout(Duration::from_millis(800), request.read(&mut answer)).await;
    assert!(
        read.is_err(),
        "the request is still in flight, not answered"
    );

    node.terminate();
    // Past the 1 s grace: the api listener is closed, the request still drains.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let (status, body) = node
        .observe("/readyz")
        .await
        .expect("the observability listener serves while the node drains");
    assert_eq!(status, 503, "{body}");
    assert!(body.contains("\"draining\""), "{body}");
    let (status, _) = node.observe("/metrics").await.expect("metrics answer");
    assert_eq!(status, 200);

    drop(request);
    assert!(node.wait_exit().success(), "the node exits once drained");
}

/// The nodes of parallel tests never share a port: a port handed out once is never handed out
/// again (main CI on 695629df read an s3 node's `/readyz` as a worker's when both got one).
#[test]
fn free_ports_are_never_handed_out_twice() {
    let ports: Vec<u16> = (0..2000).map(|_| free_port()).collect();
    let distinct: std::collections::BTreeSet<u16> = ports.iter().copied().collect();
    assert_eq!(distinct.len(), ports.len());
}
