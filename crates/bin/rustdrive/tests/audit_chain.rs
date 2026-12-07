//! A worker node chains audited events into `audit_log`. (Regression: `serve --role worker`
//! never started the audit chain writer, so production audit events were never chained, while
//! the component tests of the writer still passed.)
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (and `psql`) and `RUSTDRIVE_CONFORMANCE_ENDPOINT` (an S3
//! store with the dev credentials); skipped when either is unset.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::net::TcpListener;
use std::process::Command;
use std::time::{Duration, Instant};

use rustdrive_client::Client;
use rustdrive_client::types::PageQuery;

use support::issuer::TestIssuer;
use support::node::{Cluster, TestDatabase};

/// The writer ticks every `jobs.poll_interval_ms` (1 s by default).
const CHAIN_WAIT: Duration = Duration::from_secs(30);

#[tokio::test(flavor = "multi_thread")]
async fn a_worker_chains_audited_events() {
    let (Ok(admin_url), Ok(s3)) = (
        std::env::var("RUSTDRIVE_TEST_DATABASE_URL"),
        std::env::var("RUSTDRIVE_CONFORMANCE_ENDPOINT"),
    ) else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL or RUSTDRIVE_CONFORMANCE_ENDPOINT unset");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
    let database = TestDatabase::new(&admin_url);
    let cluster = Cluster::new(database, &s3, &issuer.url, dir.path()).await;
    let node = cluster.start("api,worker").await;

    // The first request provisions the tenant, which writes an always-audited event.
    let token = issuer.member_token("user-1", "org-audit", Duration::from_secs(600));
    let client = Client::new(&node.url()).unwrap().with_token(token);
    client.list_drives(&PageQuery::default()).await.unwrap();

    let start = Instant::now();
    loop {
        let entries = audit_entries(cluster.database_url());
        if entries > 0 {
            break;
        }
        assert!(
            start.elapsed() < CHAIN_WAIT,
            "no audit entry was chained within {CHAIN_WAIT:?}"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn audit_entries(database_url: &str) -> i64 {
    let out = Command::new("psql")
        .arg(database_url)
        .args(["-tAc", "select count(*) from audit_log"])
        .output()
        .expect("psql is needed for this test");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().parse().unwrap()
}
