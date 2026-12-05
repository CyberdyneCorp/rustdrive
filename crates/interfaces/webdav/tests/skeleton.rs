//! The endpoint skeleton (W1-CORE): plain HTTP refused unless allowed, Basic authentication
//! through the credential authenticator, and the filesystem answering `501 Not Implemented`
//! until W2-DAV lands.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;

use axum::body::Body;
use axum::http::header::{AUTHORIZATION, WWW_AUTHENTICATE};
use axum::http::{Request, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rustdrive_application::credentials::CredentialScope;
use rustdrive_application::fakes::{FakeCredentialAuthenticator, FakeWorld};
use rustdrive_domain::CredentialSecret;
use rustdrive_webdav::{DavGateway, DavSettings, router};
use tower::ServiceExt;

struct Harness {
    app: axum::Router,
    basic: String,
}

fn harness(allow_insecure_http: bool) -> Harness {
    let world = FakeWorld::new();
    let authenticator = Arc::new(FakeCredentialAuthenticator::default());
    let principal = world.principal("alice", CredentialScope::UNRESTRICTED);
    let password = CredentialSecret::app_password(&[5; CredentialSecret::APP_PASSWORD_BYTES]);
    let basic = STANDARD.encode(format!(
        "{}:{}",
        principal.key_id.as_str(),
        password.expose()
    ));
    authenticator.issue(principal, password);
    let gateway = DavGateway::new(
        Arc::new(world.services.clone()),
        authenticator,
        DavSettings {
            allow_insecure_http,
            max_lock_seconds: 3600,
        },
    );
    Harness {
        app: router(gateway),
        basic: format!("Basic {basic}"),
    }
}

async fn send(
    h: &Harness,
    method: &str,
    uri: &str,
    auth: Option<&str>,
) -> axum::response::Response {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(auth) = auth {
        req = req.header(AUTHORIZATION, auth);
    }
    h.app
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn plain_http_is_refused_unless_allowed() {
    let h = harness(false);
    let auth = h.basic.clone();
    let res = send(&h, "PROPFIND", "/dav/", Some(&auth)).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn missing_or_wrong_credentials_get_a_basic_challenge() {
    let h = harness(true);
    let wrong = format!("Basic {}", STANDARD.encode("RDKAAAAAAAAAAAAAAAAA:nope"));
    for auth in [None, Some(wrong.as_str())] {
        let res = send(&h, "PROPFIND", "/dav/", auth).await;
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{auth:?}");
        assert!(
            res.headers()[WWW_AUTHENTICATE]
                .to_str()
                .unwrap()
                .starts_with("Basic ")
        );
    }
}

#[tokio::test]
async fn the_filesystem_answers_not_implemented_until_its_stream_lands() {
    let h = harness(true);
    let auth = h.basic.clone();
    for (method, uri) in [
        ("PROPFIND", "/dav/"),
        ("GET", "/dav/personal/a.txt"),
        ("PUT", "/dav/personal/a.txt"),
        ("MKCOL", "/dav/personal/new"),
    ] {
        let res = send(&h, method, uri, Some(&auth)).await;
        assert_eq!(res.status(), StatusCode::NOT_IMPLEMENTED, "{method} {uri}");
    }
}

#[tokio::test]
async fn locks_are_not_offered_until_their_stream_lands() {
    let h = harness(true);
    let auth = h.basic.clone();
    let res = send(&h, "LOCK", "/dav/personal/a.txt", Some(&auth)).await;
    assert_eq!(res.status(), StatusCode::METHOD_NOT_ALLOWED);
}
