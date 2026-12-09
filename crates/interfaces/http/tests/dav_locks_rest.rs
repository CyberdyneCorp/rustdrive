//! REST writes honor WebDAV locks (decision C14 of D-4a.6, webdav-api spec): a `PATCH` on a
//! file another user locked is `423` with code `locked`, and the lock owner's passes.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::tenancy::TenantRouter;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::ports::{Clock, IdGen};
use rustdrive_application::uow::UnitOfWork;
use rustdrive_application::usecases::tree::{CreateFolder, create_folder};
use rustdrive_domain::{DavLock, LockDepth, LockScope, LockToken, NodeId, SubjectId};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const ALICE: &str = "alice-token";

fn app(world: &FakeWorld) -> axum::Router {
    let auth = FakeAuthenticator::default();
    auth.insert(ALICE, world.ctx("alice"));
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

/// Alice's folder `docs`, locked (depth 0) by `holder`.
async fn locked_folder(world: &FakeWorld, holder: &str) -> NodeId {
    let (_, root) = world.personal_drive("alice").await;
    let cmd = CreateFolder {
        parent: root.id,
        name: "docs".into(),
    };
    let folder = create_folder(&world.services, &world.ctx("alice"), cmd)
        .await
        .unwrap();
    let lock = DavLock {
        tenant: world.tenant(),
        token: LockToken::new(world.ids.next()),
        node: folder.id,
        owner: SubjectId::new(holder),
        owner_info: None,
        scope: LockScope::Exclusive,
        depth: LockDepth::Zero,
        expires_at: world.clock.now() + time::Duration::minutes(5),
    };
    let mut tx = world.uow.begin().await.unwrap();
    tx.dav_locks().insert(&lock).await.unwrap();
    tx.commit().await.unwrap();
    folder.id
}

async fn rename(world: &FakeWorld, id: NodeId) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(Method::PATCH)
        .uri(format!("/v1/files/{id}"))
        .header("authorization", format!("Bearer {ALICE}"))
        .header("content-type", "application/json")
        .body(Body::from(json!({"name": "renamed"}).to_string()))
        .unwrap();
    let res = app(world).oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn a_patch_on_a_node_another_user_locked_is_423_locked() {
    let world = FakeWorld::new();
    let id = locked_folder(&world, "bob").await;
    let (status, problem) = rename(&world, id).await;
    assert_eq!(status, StatusCode::LOCKED);
    assert_eq!(problem["code"], "locked");
    let state = world.uow.state().await;
    assert_eq!(state.tree.nodes[&id].name.as_str(), "docs");
}

#[tokio::test]
async fn the_lock_owners_patch_passes() {
    let world = FakeWorld::new();
    let id = locked_folder(&world, "alice").await;
    let (status, body) = rename(&world, id).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], "renamed");
}
