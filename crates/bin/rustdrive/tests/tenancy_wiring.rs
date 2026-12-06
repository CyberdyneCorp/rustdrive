//! The served binary resolves tenants: a valid token's first request provisions the tenant and
//! the caller's personal drive. (Regression: `serve` shipped with a placeholder resolver that
//! answered 503 to every authenticated request.)
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (and `psql`) and `RUSTDRIVE_CONFORMANCE_ENDPOINT` (an S3
//! store with the dev credentials); skipped when either is unset.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::net::TcpListener;
use std::time::Duration;

use rustdrive_client::Client;
use rustdrive_client::types::PageQuery;
use rustdrive_client::types::drives::DriveKind;

use support::issuer::TestIssuer;
use support::node::{Cluster, TestDatabase};

#[tokio::test(flavor = "multi_thread")]
async fn the_first_request_provisions_the_tenant_and_a_personal_drive() {
    let (Ok(admin_url), Ok(s3)) = (
        std::env::var("RUSTDRIVE_TEST_DATABASE_URL"),
        std::env::var("RUSTDRIVE_CONFORMANCE_ENDPOINT"),
    ) else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL or RUSTDRIVE_CONFORMANCE_ENDPOINT unset");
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
