//! Buckets and the request plumbing (task 2.1, 2.2).

use std::net::IpAddr;
use std::sync::Arc;

use axum::http::StatusCode;
use rustdrive_application::credentials::CredentialScope;
use rustdrive_domain::{DriveRole, NodeKind};

use super::{Harness, from_peer};

#[tokio::test]
async fn list_buckets_names_the_readable_drives_and_aliases_only() {
    let h = Harness::new().await;
    let (team, team_root) = h.world.shared_drive("Team Docs", "bob").await;
    h.world
        .add_member(team.id, "alice", DriveRole::Member)
        .await;
    let (_, finance) = h.world.shared_drive("Finance", "bob").await;
    h.world.personal_drive("bob").await;
    let reports = h.add(&team_root, "Reports", NodeKind::Folder).await;
    let invoices = h.add(&finance, "Invoices", NodeKind::Folder).await;
    h.alias("reports", &reports).await;
    h.alias("invoices", &invoices).await;

    let reply = h.get(&h.alice, "/", &[]).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.all("Name"), ["personal", "reports", "team-docs"]);
    assert_eq!(reply.one("ID").as_deref(), Some("alice"));
    assert_eq!(reply.all("CreationDate").len(), 3);
}

#[tokio::test]
async fn a_folder_scoped_key_lists_only_the_buckets_holding_its_folder() {
    let h = Harness::new().await;
    h.world.shared_drive("Team Docs", "alice").await;
    let projects = h.add(&h.root, "Projects", NodeKind::Folder).await;
    let scope = CredentialScope {
        read_only: true,
        root: Some(projects.id),
    };
    let scoped = h.key("alice", scope, 21);
    let reply = h.get(&scoped, "/", &[]).await;
    assert_eq!(reply.all("Name"), ["personal"]);
}

#[tokio::test]
async fn head_bucket_and_location_answer_for_readable_buckets_and_404_otherwise() {
    let h = Harness::new().await;
    h.world.shared_drive("Finance", "bob").await;
    let reply = h.send(h.alice.request("HEAD", "/personal", &[], &[])).await;
    assert_eq!(reply.status, StatusCode::OK);
    let reply = h.get(&h.alice, "/personal", &[("location", "")]).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert!(
        reply.text().contains("LocationConstraint"),
        "{}",
        reply.text()
    );
    for bucket in ["/finance", "/nothing-here"] {
        let reply = h.send(h.alice.request("HEAD", bucket, &[], &[])).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{bucket}");
        let reply = h.get(&h.alice, bucket, &[("location", "")]).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{bucket}");
        assert_eq!(reply.one("Code").as_deref(), Some("NoSuchBucket"));
    }
    let denials = h.denials().await;
    assert!(
        !denials.is_empty(),
        "probing an unreadable drive is recorded"
    );
}

#[tokio::test]
async fn a_bad_signature_or_a_revoked_key_is_refused() {
    let h = Harness::new().await;
    let reply = h.get(&h.alice.with_secret("wrong"), "/", &[]).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(reply.one("Code").as_deref(), Some("SignatureDoesNotMatch"));
    let key = rustdrive_domain::KeyId::parse(h.alice.key.as_str()).unwrap();
    h.authenticator.revoke(&key);
    let reply = h.get(&h.alice, "/", &[]).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(reply.one("Code").as_deref(), Some("InvalidAccessKeyId"));
}

#[tokio::test]
async fn every_answer_carries_a_request_id() {
    let h = Harness::new().await;
    let ok = h.get(&h.alice, "/", &[]).await;
    let refused = h.get(&h.alice.with_secret("wrong"), "/", &[]).await;
    let (a, b) = (
        ok.header("x-amz-request-id"),
        refused.header("x-amz-request-id"),
    );
    assert!(a.is_some_and(|id| id.len() == 36), "{a:?}");
    assert!(b.is_some());
    assert_ne!(a, b);
}

#[tokio::test]
async fn failures_are_counted_against_the_client_address_through_trusted_proxies() {
    let resolver: rustdrive_s3::auth::ClientIpResolver = Arc::new(|peer, headers| {
        headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok()?.parse().ok())
            .filter(|_: &IpAddr| peer.is_loopback())
            .unwrap_or(peer)
    });
    let h = Harness::with_gateway(|g| g.with_client_ip(resolver)).await;
    let bad = h.alice.with_secret("wrong");
    let mut req = bad.request("GET", "/", &[], &[]);
    req.headers_mut()
        .insert("x-forwarded-for", "198.51.100.4".parse().unwrap());
    h.send(from_peer(req, "127.0.0.1")).await;
    h.send(from_peer(bad.request("GET", "/", &[], &[]), "203.0.113.9"))
        .await;
    let failures = h.authenticator.signature_failures();
    let ips: Vec<Option<IpAddr>> = failures.iter().map(|p| p.client_ip).collect();
    assert_eq!(
        ips,
        ["198.51.100.4".parse().ok(), "203.0.113.9".parse().ok()]
    );
}
