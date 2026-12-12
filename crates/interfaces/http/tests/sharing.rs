//! The phase-2 public token routes: they need no bearer token, and answer 404 to an unknown
//! token and to anything that is not a well-formed token (every phase-2 route is implemented;
//! each stream's own tests cover its behavior).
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
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_domain::{Permission, Role, Scope, SubjectId, TenantId};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::Value;
use tower::ServiceExt;

const TOKEN: &str = "admin";

fn app() -> axum::Router {
    let auth = FakeAuthenticator::default();
    let ctx = RequestContext {
        install_permissions: std::collections::BTreeSet::new(),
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
        router: Arc::new(TenantRouter::single(FakeWorld::new().services)),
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

#[tokio::test]
async fn public_operations_need_no_bearer_token() {
    let t = token();
    for path in [
        format!("/v1/s/{t}"),
        format!("/v1/s/{t}/content"),
        format!("/v1/r/{t}"),
    ] {
        let (status, _, body) = call(request(Method::GET, &path, None, false)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
    }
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
