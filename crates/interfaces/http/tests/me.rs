//! `GET /v1/me` (phase 4b C9) and the api role's protected-resource document (C10).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::tenancy::TenantRouter;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use rustdrive_api_types::oauth::ProtectedResourceMetadata;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_domain::Scope;
use rustdrive_http::{ApiState, AppState, protected_resource_router, router};
use serde_json::Value;
use tower::ServiceExt;

const MEMBER: &str = "member-token";
const ADMIN: &str = "admin-token";
const NO_READ: &str = "write-only-token";

fn app(world: &FakeWorld) -> axum::Router {
    let auth = FakeAuthenticator::default();
    auth.insert(MEMBER, world.ctx("alice"));
    auth.insert(ADMIN, world.admin_ctx("root"));
    let mut write_only = world.ctx("bob");
    write_only.scopes = BTreeSet::from([Scope::Write]);
    auth.insert(NO_READ, write_only);
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services.clone())),
    };
    router(health, state)
}

async fn get(app: axum::Router, path: &str, token: Option<&str>) -> (StatusCode, Value, String) {
    let mut request = Request::get(path);
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let response = app
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let challenge = response
        .headers()
        .get(header::WWW_AUTHENTICATE)
        .map(|v| v.to_str().unwrap().to_owned())
        .unwrap_or_default();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body, challenge)
}

#[tokio::test]
async fn a_member_sees_subject_tenant_role_permissions_and_scopes() {
    let world = FakeWorld::new();
    let (status, body, _) = get(app(&world), "/v1/me", Some(MEMBER)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["subject"], "alice");
    assert_eq!(body["tenantId"], world.tenant().as_uuid().to_string());
    assert_eq!(body["roles"], serde_json::json!(["member"]));
    let permissions = body["permissions"].as_array().unwrap();
    assert!(
        permissions.contains(&"drive.create_shared".into()),
        "{body}"
    );
    assert!(!permissions.contains(&"drive.admin.audit".into()), "{body}");
    assert_eq!(
        body["scopes"],
        serde_json::json!(["rustdrive:read", "rustdrive:write"])
    );
}

#[tokio::test]
async fn an_admin_sees_the_admin_permissions_and_every_scope() {
    let world = FakeWorld::new();
    let (status, body, _) = get(app(&world), "/v1/me", Some(ADMIN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["roles"], serde_json::json!(["admin"]));
    let permissions = body["permissions"].as_array().unwrap();
    assert!(permissions.contains(&"drive.admin.audit".into()), "{body}");
    let scopes = body["scopes"].as_array().unwrap();
    assert!(scopes.contains(&"rustdrive:share".into()), "{body}");
}

#[tokio::test]
async fn without_a_token_it_is_401_with_a_bearer_challenge() {
    let world = FakeWorld::new();
    let (status, body, challenge) = get(app(&world), "/v1/me", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "unauthenticated");
    assert!(challenge.starts_with("Bearer"), "{challenge}");
    let (status, ..) = get(app(&world), "/v1/me", Some("unknown-token")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn it_needs_the_read_scope() {
    let world = FakeWorld::new();
    let (status, body, _) = get(app(&world), "/v1/me", Some(NO_READ)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "insufficient_scope");
}

#[tokio::test]
async fn the_protected_resource_document_names_issuer_and_cli_client() {
    let router = protected_resource_router(
        "https://drive.example",
        "https://id.example",
        Some("rustdrive-cli".into()),
    );
    let (status, body, _) = get(router, "/.well-known/oauth-protected-resource", None).await;
    assert_eq!(status, StatusCode::OK);
    let document: ProtectedResourceMetadata = serde_json::from_value(body).unwrap();
    assert_eq!(document.resource, "https://drive.example");
    assert_eq!(document.authorization_servers, ["https://id.example"]);
    assert_eq!(
        document.rustdrive_cli_client_id.as_deref(),
        Some("rustdrive-cli")
    );
    // Only the scopes REST routes ask for: never the MCP-only `rustdrive:share`.
    assert_eq!(
        document.scopes_supported,
        ["rustdrive:read", "rustdrive:write", "rustdrive:admin"]
    );
    let router = protected_resource_router("https://d", "https://id", None);
    let (_, body, _) = get(router, "/.well-known/oauth-protected-resource", None).await;
    assert!(body.get("rustdrive_cli_client_id").is_none(), "{body}");
}
