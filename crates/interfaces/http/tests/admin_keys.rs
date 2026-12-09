//! `GET /v1/admin/keys`, `POST /v1/admin/keys/rotate` and `POST /v1/admin/keys/shred` against
//! the fakes.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::tenancy::TenantRouter;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::ErrorCode;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::usecases::keys::testing::{
    add_version, provision_keys, read_blob, store_blob,
};
use rustdrive_application::usecases::keys::{KeyManager, Step};
use rustdrive_domain::{BlobId, EventKind, NodeId, Scope};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;

const ADMIN: &str = "admin-token";
/// Admin scope, but not the `drive.admin.keys` permission.
const SCOPED_MEMBER: &str = "scoped-member-token";

fn app(world: &FakeWorld) -> axum::Router {
    let auth = FakeAuthenticator::default();
    auth.insert(ADMIN, world.admin_ctx("root"));
    let mut scoped = world.ctx("alice");
    scoped.scopes = BTreeSet::from([Scope::Read, Scope::Write, Scope::Admin]);
    auth.insert(SCOPED_MEMBER, scoped);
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

async fn send(
    world: &FakeWorld,
    method: Method,
    path: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let builder = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"));
    let req = match body {
        Some(json) => builder
            .header("content-type", "application/json")
            .body(Body::from(json.to_string())),
        None => builder.body(Body::empty()),
    };
    let res = app(world).oneshot(req.unwrap()).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// A world whose tenant has readable keys and one stored blob, shared by versions 100 and 101.
async fn world_with_content() -> (FakeWorld, BlobId) {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    let s = &world.services;
    let blob = store_blob(
        &*s.uow,
        &s.keys,
        world.blobs.clone(),
        world.tenant(),
        1,
        b"report",
    )
    .await;
    for (node, version) in [(7, 100), (8, 101)] {
        let node = NodeId::from_uuid(Uuid::from_u128(node));
        add_version(&*s.uow, &blob, node, version).await;
    }
    (world, blob.id)
}

async fn read(world: &FakeWorld, blob: BlobId) -> Result<Vec<u8>, ErrorCode> {
    let s = &world.services;
    read_blob(&*s.uow, &s.keys, &*world.blobs, world.tenant(), blob)
        .await
        .map_err(|e| e.code())
}

fn version(n: u128) -> String {
    Uuid::from_u128(n).to_string()
}

#[tokio::test]
async fn status_and_rotation_report_kek_versions_and_progress() {
    let (world, blob) = world_with_content().await;

    let (status, body) = send(&world, Method::GET, "/v1/admin/keys", ADMIN, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["activeKekVersion"], 1);
    assert_eq!(body["cipher"], "xchacha20poly1305");
    assert_eq!(body["rotation"], Value::Null);

    let (status, started) = send(&world, Method::POST, "/v1/admin/keys/rotate", ADMIN, None).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    assert_eq!(started["fromVersion"], 1);
    assert_eq!(started["toVersion"], 2);
    assert_eq!(started["state"], "running");

    // The worker re-wraps the DEKs.
    let keys = KeyManager::from_services(&world.services);
    let id: Uuid = started["id"].as_str().unwrap().parse().unwrap();
    while keys.rotation_step(world.tenant(), id, 10).await.unwrap() == Step::More {}

    let (_, body) = send(&world, Method::GET, "/v1/admin/keys", ADMIN, None).await;
    assert_eq!(body["activeKekVersion"], 2);
    assert_eq!(body["rotation"]["state"], "completed");
    assert_eq!(body["rotation"]["rewrapped"], 1);
    assert!(body["rotation"]["finishedAt"].is_string(), "{body}");
    assert_eq!(read(&world, blob).await.unwrap(), b"report");
}

#[tokio::test]
async fn shredding_a_blob_makes_its_versions_gone() {
    let (world, blob) = world_with_content().await;
    let request = serde_json::json!({ "target": "blob", "versionId": version(100) });
    let (status, body) = send(
        &world,
        Method::POST,
        "/v1/admin/keys/shred",
        ADMIN,
        Some(request),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(read(&world, blob).await, Err(ErrorCode::ContentDestroyed));
    let events = world.uow.events_of(EventKind::KeyDekShredded).await;
    assert_eq!(events.len(), 1);
    assert!(events[0].audited);
}

#[tokio::test]
async fn shredding_the_tenant_needs_the_tenant_id_as_confirmation() {
    let (world, blob) = world_with_content().await;
    let shred = |body: Value| {
        send(
            &world,
            Method::POST,
            "/v1/admin/keys/shred",
            ADMIN,
            Some(body),
        )
    };

    let (status, body) = shred(serde_json::json!({ "target": "tenant" })).await;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("invalid_request"))
    );
    let wrong = serde_json::json!({ "target": "tenant", "confirmTenantId": version(0xB) });
    let (status, _) = shred(wrong).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(read(&world, blob).await.unwrap(), b"report");

    let tenant = world.tenant().to_string();
    let right = serde_json::json!({ "target": "tenant", "confirmTenantId": tenant });
    let (status, body) = shred(right).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(read(&world, blob).await, Err(ErrorCode::ContentDestroyed));
    let (_, body) = send(&world, Method::GET, "/v1/admin/keys", ADMIN, None).await;
    assert_eq!(body["activeKekVersion"], 2);
    assert_eq!(
        world.uow.events_of(EventKind::KeyKekShredded).await.len(),
        1
    );
}

#[tokio::test]
async fn blob_shred_without_a_version_or_of_an_unknown_one_fails() {
    let (world, _) = world_with_content().await;
    let missing = serde_json::json!({ "target": "blob" });
    let (status, _) = send(
        &world,
        Method::POST,
        "/v1/admin/keys/shred",
        ADMIN,
        Some(missing),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let unknown = serde_json::json!({ "target": "blob", "versionId": version(999) });
    let (status, body) = send(
        &world,
        Method::POST,
        "/v1/admin/keys/shred",
        ADMIN,
        Some(unknown),
    )
    .await;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("not_found"))
    );
}

#[tokio::test]
async fn non_admins_get_403_and_every_denial_is_audited() {
    let (world, blob) = world_with_content().await;
    let shred = serde_json::json!({ "target": "blob", "versionId": version(100) });
    let calls = [
        (Method::GET, "/v1/admin/keys", None),
        (Method::POST, "/v1/admin/keys/rotate", None),
        (Method::POST, "/v1/admin/keys/shred", Some(shred)),
    ];
    for (method, path, body) in calls {
        let (status, answer) = send(&world, method, path, SCOPED_MEMBER, body).await;
        assert_eq!(
            (status, answer["code"].as_str()),
            (StatusCode::FORBIDDEN, Some("forbidden")),
            "{path}"
        );
    }
    let denials = world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denials.len(), 3);
    assert!(denials.iter().all(|d| d.audited));
    assert!(
        denials
            .iter()
            .all(|d| d.payload["needed"] == "drive.admin.keys")
    );
    assert_eq!(read(&world, blob).await.unwrap(), b"report");
    let started = world.uow.events_of(EventKind::KeyRotationStarted).await;
    assert_eq!(started.len(), 0);
}
