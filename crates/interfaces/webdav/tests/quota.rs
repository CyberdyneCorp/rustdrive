//! Storage quotas over WebDAV (quotas task 4.5): `507` with a plain-text reason on PUT (before
//! the body) and COPY, the writes a full tenant still makes, and the RFC 4331 properties.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::Body;
use axum::http::StatusCode;
use axum::http::header::CONTENT_LENGTH;
use bytes::Bytes;
use common::{Dav, Reply, empty, put, req, transfer};
use futures::StreamExt as _;
use rustdrive_application::credentials::CredentialScope;
use rustdrive_application::ports::Clock;
use rustdrive_domain::SubjectId;

const ALL: CredentialScope = CredentialScope::UNRESTRICTED;

async fn alice() -> (Dav, String) {
    let dav = Dav::new().await;
    dav.world.personal_drive("alice").await;
    let auth = dav.login("alice", ALL);
    (dav, auth)
}

/// Limits the tenant to `bytes`, its counters reconciled.
async fn limit(dav: &Dav, bytes: u64) {
    let (tenant, now) = (dav.world.tenant(), dav.world.clock.now());
    let state = dav.world.uow.shared_state();
    let mut state = state.lock().await;
    state.usage.limit_tenant(tenant, Some(bytes), now);
}

/// Caps alice at `bytes` in a tenant with ample room.
async fn cap_alice(dav: &Dav, bytes: u64) {
    limit(dav, 1 << 40).await;
    let key = (dav.world.tenant(), SubjectId::new("alice"));
    let state = dav.world.uow.shared_state();
    state.lock().await.usage.users.entry(key).or_default().cap = Some(bytes);
}

/// A body that counts the bytes taken from it.
fn counting(data: &'static [u8], read: Arc<AtomicUsize>) -> Body {
    let stream = futures::stream::iter([data]).map(move |piece| {
        read.fetch_add(piece.len(), Ordering::SeqCst);
        Ok::<_, std::io::Error>(Bytes::from_static(piece))
    });
    Body::from_stream(stream)
}

fn assert_insufficient_storage(res: &Reply, scope: &str) {
    assert_eq!(
        res.status,
        StatusCode::INSUFFICIENT_STORAGE,
        "{}",
        res.text()
    );
    let kind = res.headers["content-type"].to_str().unwrap();
    assert!(kind.starts_with("text/plain"), "{kind}");
    assert!(res.text().contains(scope), "{scope}: {}", res.text());
}

async fn stored_versions(dav: &Dav) -> usize {
    dav.world.uow.state().await.versions.versions.len()
}

#[tokio::test]
async fn a_put_past_the_limit_is_507_before_its_body_and_stores_nothing() {
    let (dav, alice) = alice().await;
    limit(&dav, 3).await;
    let read = Arc::new(AtomicUsize::new(0));
    let request = req("PUT", "/dav/personal/a.txt", &alice)
        .header(CONTENT_LENGTH, 10)
        .body(counting(b"0123456789", read.clone()))
        .unwrap();
    let res = dav.send(request).await;
    assert_insufficient_storage(&res, "the organization");
    assert_eq!(read.load(Ordering::SeqCst), 0, "no body byte read");
    assert_eq!(dav.nodes("a.txt").await, Vec::new());
    assert_eq!(stored_versions(&dav).await, 0);

    // Finder announces the length in `X-Expected-Entity-Length` and sends no Content-Length.
    let request = req("PUT", "/dav/personal/b.txt", &alice)
        .header("x-expected-entity-length", "10")
        .body(counting(b"0123456789", read.clone()))
        .unwrap();
    let res = dav.send(request).await;
    assert_insufficient_storage(&res, "the organization");
    assert_eq!(read.load(Ordering::SeqCst), 0, "no body byte read");
    assert_eq!(dav.nodes("b.txt").await, Vec::new());

    let res = dav.send(put("/dav/personal/c.txt", &alice, b"abc")).await;
    assert_eq!(res.status, StatusCode::CREATED, "{}", res.text());
}

#[tokio::test]
async fn a_put_past_the_users_cap_names_the_cap() {
    let (dav, alice) = alice().await;
    cap_alice(&dav, 3).await;
    let res = dav.send(put("/dav/personal/a.txt", &alice, b"hello")).await;
    assert_insufficient_storage(&res, "your storage cap");
    assert_eq!(dav.nodes("a.txt").await, Vec::new());
}

#[tokio::test]
async fn a_copy_past_the_limit_is_507_and_a_full_tenant_still_moves_reads_and_deletes() {
    let (dav, alice) = alice().await;
    let res = dav.send(put("/dav/personal/a.txt", &alice, b"12345")).await;
    assert_eq!(res.status, StatusCode::CREATED, "{}", res.text());
    limit(&dav, 4).await;

    let copy = transfer("COPY", "/dav/personal/a.txt", "/dav/personal/b.txt", &alice);
    let res = dav.send(copy).await;
    assert_insufficient_storage(&res, "the organization");
    assert_eq!(dav.nodes("b.txt").await, Vec::new());
    assert_eq!(stored_versions(&dav).await, 1);

    let mv = transfer("MOVE", "/dav/personal/a.txt", "/dav/personal/c.txt", &alice);
    let res = dav.send(mv).await;
    assert_eq!(res.status, StatusCode::CREATED, "{}", res.text());
    let res = dav.send(empty("GET", "/dav/personal/c.txt", &alice)).await;
    assert_eq!(res.body.as_ref(), b"12345");
    let res = dav
        .send(empty("MKCOL", "/dav/personal/folder", &alice))
        .await;
    assert_eq!(res.status, StatusCode::CREATED, "{}", res.text());
    let res = dav
        .send(empty("DELETE", "/dav/personal/c.txt", &alice))
        .await;
    assert_eq!(res.status, StatusCode::NO_CONTENT, "{}", res.text());
}

const QUOTA_PROPS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:propfind xmlns:D="DAV:"><D:prop><D:quota-used-bytes/><D:quota-available-bytes/></D:prop></D:propfind>"#;

async fn quota_props(dav: &Dav, auth: &str) -> String {
    let request = req("PROPFIND", "/dav/personal/", auth)
        .header("depth", "0")
        .header("content-type", "application/xml")
        .body(Body::from(QUOTA_PROPS))
        .unwrap();
    let res = dav.send(request).await;
    assert_eq!(res.status, StatusCode::MULTI_STATUS, "{}", res.text());
    res.text()
}

/// The value of property `name` in a multi-status body, if it has one (a property the server
/// does not answer is listed empty, under `404`).
fn value(xml: &str, name: &str) -> Option<String> {
    let close = format!("</D:{name}>");
    let end = xml.find(&close)?;
    let start = xml[..end].rfind('>')? + 1;
    Some(xml[start..end].to_owned()).filter(|v| !v.is_empty())
}

#[tokio::test]
async fn propfind_answers_the_callers_cap_when_it_is_the_tighter_scope() {
    let (dav, alice) = alice().await;
    cap_alice(&dav, 10).await;
    let res = dav.send(put("/dav/personal/a.txt", &alice, b"1234")).await;
    assert_eq!(res.status, StatusCode::CREATED, "{}", res.text());
    let xml = quota_props(&dav, &alice).await;
    assert_eq!(
        value(&xml, "quota-used-bytes").as_deref(),
        Some("4"),
        "{xml}"
    );
    assert_eq!(
        value(&xml, "quota-available-bytes").as_deref(),
        Some("6"),
        "{xml}"
    );
}

#[tokio::test]
async fn propfind_answers_the_tenant_limit_when_it_is_the_tighter_scope() {
    let (dav, alice) = alice().await;
    let res = dav.send(put("/dav/personal/a.txt", &alice, b"1234")).await;
    assert_eq!(res.status, StatusCode::CREATED, "{}", res.text());
    limit(&dav, 9).await;
    let xml = quota_props(&dav, &alice).await;
    assert_eq!(
        value(&xml, "quota-used-bytes").as_deref(),
        Some("4"),
        "{xml}"
    );
    assert_eq!(
        value(&xml, "quota-available-bytes").as_deref(),
        Some("5"),
        "{xml}"
    );
}

#[tokio::test]
async fn without_any_limit_there_are_no_available_bytes() {
    let (dav, alice) = alice().await;
    let res = dav.send(put("/dav/personal/a.txt", &alice, b"1234")).await;
    assert_eq!(res.status, StatusCode::CREATED, "{}", res.text());
    let xml = quota_props(&dav, &alice).await;
    assert_eq!(
        value(&xml, "quota-used-bytes").as_deref(),
        Some("4"),
        "{xml}"
    );
    assert_eq!(value(&xml, "quota-available-bytes"), None, "{xml}");
}
