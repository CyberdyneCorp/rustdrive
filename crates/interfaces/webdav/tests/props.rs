//! Task 3.3: dead properties in `dav.props`, and `Depth: infinity` refused.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod common;

use axum::body::Body;
use axum::http::StatusCode;
use common::{Dav, propfind, put, req};
use rustdrive_application::credentials::CredentialScope;
use rustdrive_application::usecases::metadata;
use rustdrive_domain::EventKind;

const ALL: CredentialScope = CredentialScope::UNRESTRICTED;

const SET_COLOR: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:propertyupdate xmlns:D="DAV:" xmlns:x="urn:example">
  <D:set><D:prop><x:color>blue</x:color></D:prop></D:set>
</D:propertyupdate>"#;

const REMOVE_COLOR: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:propertyupdate xmlns:D="DAV:" xmlns:x="urn:example">
  <D:remove><D:prop><x:color/></D:prop></D:remove>
</D:propertyupdate>"#;

const FIND_COLOR: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:propfind xmlns:D="DAV:"><D:prop><x:color xmlns:x="urn:example"/></D:prop></D:propfind>"#;

fn xml(method: &str, uri: &str, auth: &str, body: &str) -> axum::http::Request<Body> {
    req(method, uri, auth)
        .header("depth", "0")
        .header("content-type", "application/xml")
        .body(Body::from(body.to_owned()))
        .unwrap()
}

async fn with_file() -> (Dav, String) {
    let dav = Dav::new().await;
    dav.world.personal_drive("alice").await;
    let alice = dav.login("alice", ALL);
    let res = dav.send(put("/dav/personal/a.txt", &alice, b"a")).await;
    assert_eq!(res.status, StatusCode::CREATED);
    (dav, alice)
}

#[tokio::test]
async fn a_dead_property_round_trips_through_dav_props() {
    let (dav, alice) = with_file().await;
    let res = dav
        .send(xml("PROPPATCH", "/dav/personal/a.txt", &alice, SET_COLOR))
        .await;
    assert_eq!(res.status, StatusCode::MULTI_STATUS, "{}", res.text());
    assert!(res.text().contains("200 OK"), "{}", res.text());
    assert_eq!(dav.events(EventKind::MetadataUpdated).await, 1);

    let res = dav
        .send(xml("PROPFIND", "/dav/personal/a.txt", &alice, FIND_COLOR))
        .await;
    assert_eq!(res.status, StatusCode::MULTI_STATUS);
    let text = res.text();
    assert!(text.contains(">blue</"), "{text}");
    assert!(text.contains("urn:example"), "{text}");

    let res = dav.send(propfind("/dav/personal/a.txt", &alice, "0")).await;
    assert!(
        res.text().contains(">blue</"),
        "allprop lists it: {}",
        res.text()
    );

    let file = dav.node("a.txt").await;
    let entry = metadata::get_metadata(
        &dav.world.services,
        &dav.world.ctx("alice"),
        file.id,
        "dav.props",
    )
    .await
    .unwrap();
    let stored = entry.doc.as_map()["{urn:example}color"].as_str().unwrap();
    assert!(stored.contains(">blue</"), "{stored}");
}

#[tokio::test]
async fn a_removed_property_is_gone() {
    let (dav, alice) = with_file().await;
    dav.send(xml("PROPPATCH", "/dav/personal/a.txt", &alice, SET_COLOR))
        .await;
    let res = dav
        .send(xml(
            "PROPPATCH",
            "/dav/personal/a.txt",
            &alice,
            REMOVE_COLOR,
        ))
        .await;
    assert_eq!(res.status, StatusCode::MULTI_STATUS, "{}", res.text());
    let res = dav
        .send(xml("PROPFIND", "/dav/personal/a.txt", &alice, FIND_COLOR))
        .await;
    assert!(res.text().contains("404 Not Found"), "{}", res.text());
    assert!(!res.text().contains(">blue</"));
}

#[tokio::test]
async fn a_read_only_password_cannot_set_properties() {
    let (dav, _) = with_file().await;
    let read_only = CredentialScope {
        read_only: true,
        root: None,
    };
    let reader = dav.login_with_key("alice", read_only, 5);
    let res = dav
        .send(xml("PROPPATCH", "/dav/personal/a.txt", &reader, SET_COLOR))
        .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN, "{}", res.text());
    assert_eq!(dav.events(EventKind::MetadataUpdated).await, 0);
}

#[tokio::test]
async fn propfind_with_infinite_depth_is_refused_with_its_precondition() {
    let (dav, alice) = with_file().await;
    let res = dav
        .send(propfind("/dav/personal/", &alice, "infinity"))
        .await;
    assert_eq!(res.status, StatusCode::FORBIDDEN);
    assert!(
        res.text().contains("propfind-finite-depth"),
        "{}",
        res.text()
    );
}
