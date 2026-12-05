//! The phase-4a REST contract (W1-CORE): `/v1/access-keys` and `/v1/admin/bucket-aliases`
//! authenticate and check scopes; the access-key routes answer 501 until W2-CREDS lands.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const ALICE: &str = "alice-token";
const ADMIN: &str = "admin-token";

fn app() -> axum::Router {
    let world = FakeWorld::new();
    let auth = FakeAuthenticator::default();
    auth.insert(ALICE, world.ctx("alice"));
    auth.insert(ADMIN, world.admin_ctx("root"));
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        services: Arc::new(world.services.clone()),
    };
    router(health, state)
}

async fn call(
    method: Method,
    path: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(bearer) = bearer {
        builder = builder.header("authorization", format!("Bearer {bearer}"));
    }
    let req = match body {
        Some(json) => builder
            .header("content-type", "application/json")
            .body(Body::from(json.to_string())),
        None => builder.body(Body::empty()),
    };
    let res = app().oneshot(req.unwrap()).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn access_key_routes_answer_501_after_authentication() {
    let create = json!({"kind": "s3", "label": "backup", "readOnly": true});
    let cases = [
        (Method::POST, "/v1/access-keys", Some(create)),
        (Method::GET, "/v1/access-keys", None),
        (Method::DELETE, "/v1/access-keys/RDKABCDEFGHIJKLMNOPQ", None),
    ];
    for (method, path, body) in cases {
        let (status, _) = call(method.clone(), path, None, body.clone()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
        let (status, problem) = call(method.clone(), path, Some(ALICE), body).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{method} {path}");
        assert_eq!(problem["code"], "not_implemented");
    }
}

#[tokio::test]
async fn a_malformed_create_request_is_400_before_501() {
    let (status, _) = call(
        Method::POST,
        "/v1/access-keys",
        Some(ALICE),
        Some(json!({"kind": "ftp", "label": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn bucket_alias_routes_need_the_admin_scope() {
    let create = json!({"name": "invoices", "folderId": "00000000-0000-0000-0000-000000000001"});
    let cases = [
        (
            Method::GET,
            "/v1/admin/bucket-aliases",
            None,
            StatusCode::OK,
        ),
        (
            Method::POST,
            "/v1/admin/bucket-aliases",
            Some(create),
            StatusCode::NOT_FOUND,
        ),
        (
            Method::DELETE,
            "/v1/admin/bucket-aliases/invoices",
            None,
            StatusCode::NOT_FOUND,
        ),
    ];
    for (method, path, body, admin) in cases {
        let (status, problem) = call(method.clone(), path, Some(ALICE), body.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
        assert_eq!(problem["code"], "insufficient_scope");
        let (status, _) = call(method.clone(), path, Some(ADMIN), body).await;
        assert_eq!(status, admin, "{method} {path}");
    }
}
