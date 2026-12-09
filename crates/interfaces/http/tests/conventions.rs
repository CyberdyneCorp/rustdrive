//! The API conventions are installed on the real `/v1` router (their behavior is unit-tested in
//! `src/conventions`).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_http::{ApiState, AppState, PageTokens, router_with_page_tokens};
use serde_json::Value;
use tower::ServiceExt;

const MEMBER: &str = "member-token";
const FILE: &str = "/v1/files/0190a5e0-0000-7000-8000-000000000001";

fn app() -> axum::Router {
    let world = FakeWorld::new();
    let auth = FakeAuthenticator::default();
    auth.insert(MEMBER, world.ctx("alice"));
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services)),
    };
    router_with_page_tokens(health, state, PageTokens::new(b"shared-key"))
}

async fn code_of(request: Request<Body>) -> (StatusCode, String) {
    let response = app().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    (status, body["code"].as_str().unwrap().to_owned())
}

#[tokio::test]
async fn idempotency_keys_are_checked_on_json_creates() {
    let request = Request::builder()
        .method(Method::POST)
        .uri("/v1/files")
        .header("authorization", format!("Bearer {MEMBER}"))
        .header("content-type", "application/json")
        .header("idempotency-key", "has space")
        .body(Body::from("{}"))
        .unwrap();
    assert_eq!(
        code_of(request).await,
        (StatusCode::BAD_REQUEST, "invalid_request".to_owned())
    );
}

#[tokio::test]
async fn conditional_headers_are_checked_on_reads() {
    let request = Request::builder()
        .uri(FILE)
        .header("authorization", format!("Bearer {MEMBER}"))
        .header("if-none-match", "not-quoted")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        code_of(request).await,
        (StatusCode::BAD_REQUEST, "invalid_request".to_owned())
    );
}
