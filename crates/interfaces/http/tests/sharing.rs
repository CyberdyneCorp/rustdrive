//! The phase-2 contract stubs: every sharing, link, file-request and group operation is routed
//! and answers 501 problem+json until its stream lands; the public token routes need no bearer
//! token and answer 404 for anything that is not a well-formed token.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http_body_util::BodyExt;
use rustdrive_application::RequestContext;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_domain::{Permission, Role, Scope, SubjectId, TenantId};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::Value;
use tower::ServiceExt;

const TOKEN: &str = "admin";

fn app() -> axum::Router {
    let auth = FakeAuthenticator::default();
    let ctx = RequestContext {
        tenant: TenantId::from_uuid(uuid::Uuid::now_v7()),
        subject: SubjectId::new("alice"),
        roles: [Role::Admin].into(),
        permissions: Permission::ALL.into(),
        scopes: Scope::ALL.into(),
        request_id: None,
    };
    auth.insert(TOKEN, ctx);
    let health = ApiState {
        probes: vec![],
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let app = AppState {
        auth: Arc::new(auth),
        services: Arc::new(FakeWorld::new().services),
    };
    router(health, app)
}

async fn call(req: Request<Body>) -> (StatusCode, String, Value) {
    let res = app().oneshot(req).await.unwrap();
    let status = res.status();
    let content_type = res
        .headers()
        .get("content-type")
        .map(|v| v.to_str().unwrap().to_owned())
        .unwrap_or_default();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        content_type,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn request(method: Method, path: &str, body: Option<&str>, bearer: bool) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(path);
    if bearer {
        builder = builder.header("authorization", format!("Bearer {TOKEN}"));
    }
    match body {
        Some(json) => builder
            .header("content-type", "application/json")
            .body(Body::from(json.to_owned())),
        None => builder.body(Body::empty()),
    }
    .unwrap()
}

fn token() -> String {
    URL_SAFE_NO_PAD.encode([42u8; 32])
}

async fn assert_not_implemented(req: Request<Body>) {
    let label = format!("{} {}", req.method(), req.uri());
    let (status, content_type, body) = call(req).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{label}: {body}");
    assert_eq!(content_type, "application/problem+json", "{label}");
    assert_eq!(body["code"], "not_implemented", "{label}");
}

#[tokio::test]
async fn authenticated_phase_2_operations_are_501_stubs() {
    use Method as M;
    let file = "/v1/files/0190a5e0-0000-7000-8000-000000000001";
    let permission = format!("{file}/permissions/0190a5e0-0000-7000-8000-000000000006");
    let request_id = "/v1/requests/0190a5e0-0000-7000-8000-000000000008";
    let group = "/v1/admin/groups/0190a5e0-0000-7000-8000-000000000007";
    let member = format!("{group}/members/carol");
    let grant = r#"{"subject":{"type":"group","id":"0190a5e0-0000-7000-8000-000000000007"},"role":"editor"}"#;
    let cases: Vec<(Method, String, Option<&str>)> = vec![
        (M::GET, format!("{file}/permissions"), None),
        (M::POST, format!("{file}/permissions"), Some(grant)),
        (
            M::PATCH,
            permission.clone(),
            Some(r#"{"role":"commenter"}"#),
        ),
        (M::DELETE, permission, None),
        (
            M::POST,
            format!("{file}/transfer-ownership"),
            Some(r#"{"newOwner":"carol","previousOwnerRole":"viewer"}"#),
        ),
        (M::GET, "/v1/shared-with-me".into(), None),
        (M::GET, format!("{file}/links"), None),
        (
            M::POST,
            format!("{file}/links"),
            Some(r#"{"role":"view","password":"pw","maxDownloads":3}"#),
        ),
        (
            M::DELETE,
            "/v1/links/0190a5e0-0000-7000-8000-000000000005".into(),
            None,
        ),
        (
            M::GET,
            "/v1/folders/0190a5e0-0000-7000-8000-000000000009/requests".into(),
            None,
        ),
        (
            M::POST,
            "/v1/folders/0190a5e0-0000-7000-8000-000000000009/requests".into(),
            Some(r#"{"title":"Receipts","allowedMimeTypes":["image/*"]}"#),
        ),
        (M::PATCH, request_id.into(), Some(r#"{"closed":true}"#)),
        (M::DELETE, request_id.into(), None),
        (M::GET, "/v1/admin/groups".into(), None),
        (
            M::POST,
            "/v1/admin/groups".into(),
            Some(r#"{"name":"Finance"}"#),
        ),
        (M::DELETE, group.into(), None),
        (M::GET, format!("{group}/members"), None),
        (M::PUT, member.clone(), None),
        (M::DELETE, member, None),
    ];
    for (method, path, body) in cases {
        assert_not_implemented(request(method, &path, body, true)).await;
    }
}

#[tokio::test]
async fn public_operations_need_no_bearer_token() {
    let t = token();
    for path in [
        format!("/v1/s/{t}"),
        format!("/v1/s/{t}/content"),
        format!("/v1/r/{t}"),
    ] {
        assert_not_implemented(request(Method::GET, &path, None, false)).await;
    }
    let upload = Request::post(format!("/v1/r/{t}/uploads?name=a.pdf&uploaderName=Bob"))
        .header("content-type", "application/octet-stream")
        .body(Body::from("%PDF-1.7"))
        .unwrap();
    assert_not_implemented(upload).await;
}

#[tokio::test]
async fn malformed_public_tokens_are_404_like_unknown_ones() {
    let short = URL_SAFE_NO_PAD.encode([42u8; 31]);
    let padded = base64::engine::general_purpose::URL_SAFE.encode([42u8; 32]);
    for bad in [short.as_str(), padded.as_str(), "not-a-token"] {
        for path in [format!("/v1/s/{bad}"), format!("/v1/r/{bad}")] {
            let (status, content_type, body) = call(request(Method::GET, &path, None, false)).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
            assert_eq!(content_type, "application/problem+json", "{path}");
            assert_eq!(body["code"], "not_found", "{path}");
        }
    }
}

#[tokio::test]
async fn the_link_password_header_does_not_change_the_answer_to_a_bad_token() {
    let req = Request::get("/v1/s/short")
        .header("rustdrive-link-password", "hunter2")
        .body(Body::empty())
        .unwrap();
    let (status, _, body) = call(req).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(!body.to_string().contains("hunter2"));
}
