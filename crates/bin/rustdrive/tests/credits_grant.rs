//! `rustdrive admin credits grant` against a served node (phase 6, task 3.8): the operator's
//! grant shows in `GET /v1/admin/credits` for tenant admins, members get 403, and the worker
//! chains the `credits.granted` event into the audit log as `operator:cli`.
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
use rustdrive_client::types::credits::LedgerKind;

use support::issuer::TestIssuer;
use support::node::{Cluster, fresh_database};

const ORG: &str = "org-credits";
/// The audit writer ticks every `jobs.poll_interval_ms` (1 s by default).
const CHAIN_WAIT: Duration = Duration::from_secs(30);

#[tokio::test(flavor = "multi_thread")]
async fn an_operator_grant_is_audited_and_shown_to_tenant_admins() {
    let (Ok(admin_url), Ok(s3)) = (
        std::env::var("RUSTDRIVE_TEST_DATABASE_URL"),
        std::env::var("RUSTDRIVE_CONFORMANCE_ENDPOINT"),
    ) else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL or RUSTDRIVE_CONFORMANCE_ENDPOINT unset");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
    let database = fresh_database(&admin_url);
    let cluster = Cluster::new(&database, &s3, &issuer.url, dir.path()).await;
    let node = cluster.start("api,worker").await;

    let unknown = cluster.run(&[
        "admin",
        "credits",
        "grant",
        "--tenant",
        ORG,
        "--winston",
        "1",
    ]);
    assert!(!unknown.status.success(), "no tenant exists yet");
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("no tenant for organization"));

    // The first request provisions the tenant.
    let lifetime = Duration::from_secs(600);
    let admin = Client::new(&node.url())
        .unwrap()
        .with_token(issuer.admin_token("root", ORG, lifetime));
    admin.list_drives(&PageQuery::default()).await.unwrap();

    let out = cluster.run(&[
        "admin",
        "credits",
        "grant",
        "--tenant",
        ORG,
        "--winston",
        "500",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        stdout,
        format!("granted 500 winston to tenant {ORG}; balance 500 winston\n")
    );

    let credits = admin.get_credits(&PageQuery::default()).await.unwrap();
    assert_eq!(credits.balance, "500");
    assert_eq!(credits.ledger.len(), 1);
    assert_eq!(credits.ledger[0].kind, LedgerKind::Grant);
    assert_eq!(credits.ledger[0].actor.as_deref(), Some("operator:cli"));

    let member = Client::new(&node.url())
        .unwrap()
        .with_token(issuer.member_token("user-1", ORG, lifetime));
    let err = member.get_credits(&PageQuery::default()).await.unwrap_err();
    assert_eq!(err.status(), Some(403));

    wait_for_audit_entry(&database);
    drop(node);
    drop_database(&admin_url, &database);
}

fn wait_for_audit_entry(database: &str) {
    let query = "select count(*) from audit_log \
                 where action = 'credits.granted' and actor_id = 'operator:cli'";
    let start = Instant::now();
    while psql(database, query) != "1" {
        assert!(
            start.elapsed() < CHAIN_WAIT,
            "credits.granted was not chained within {CHAIN_WAIT:?}"
        );
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn drop_database(admin_url: &str, database: &str) {
    let (_, name) = database.rsplit_once('/').unwrap();
    psql(
        admin_url,
        &format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"),
    );
}

fn psql(url: &str, sql: &str) -> String {
    let out = Command::new("psql")
        .arg(url)
        .args(["-tAc", sql])
        .output()
        .expect("psql is needed for this test");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}
