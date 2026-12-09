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
    let (_, metrics) = node.observe("/metrics").await.unwrap();
    assert!(
        metrics.contains("rustdrive_ready{dependency=\"identity_provider\"} 0"),
        "{metrics}"
    );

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
