//! `/v1/files/{fileId}/versions`: list (paged, newest first), get, label, keep-forever, restore
//! and delete; 404 without access and 403 without the needed access (decision A15). Files and
//! versions are seeded through the repositories over the in-memory fakes.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::ports::{Clock, IdGen};
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::{Tx, UnitOfWork};
use rustdrive_domain::{
    Access, Blob, BlobId, BlobState, Cipher, EventKind, KekVersion, NewNode, Node, NodeId,
    NodeKind, NodeName, Scope, SubjectId, Version, VersionId,
};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const ALICE: &str = "alice-token";
const BOB: &str = "bob-token";
const READER: &str = "reader-token";
const READ_SCOPE: &str = "read-scope-token";
const EVE: &str = "eve-token";
const OUTSIDER: &str = "other-tenant-token";

struct Api {
    world: FakeWorld,
    app: axum::Router,
    file: Node,
    versions: Vec<Version>,
}

/// Alice's personal drive with `report.txt` at three versions (each on its own blob). Bob may
/// write to it but not manage it, Rita may only read it, Eve has no access, and one of Alice's
/// tokens carries the read scope only.
async fn api() -> Api {
    let world = FakeWorld::new();
    let auth = FakeAuthenticator::default();
    auth.insert(ALICE, world.ctx("alice"));
    auth.insert(BOB, world.ctx("bob"));
    auth.insert(READER, world.ctx("rita"));
    auth.insert(EVE, world.ctx("eve"));
    let mut read_scope = world.ctx("alice");
    read_scope.scopes.remove(&Scope::Write);
    auth.insert(READ_SCOPE, read_scope);
    let mut outsider = world.ctx("alice");
    outsider.tenant = world.other_tenant();
    auth.insert(OUTSIDER, outsider);

    let (drive, root) = world.personal_drive("alice").await;
    world.authz.grant_drive("bob", drive.id, Access::Write);
    world.authz.grant_drive("rita", drive.id, Access::Read);
    let (file, versions) = seed_file(&world, &root, 3).await;

    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services.clone())),
    };
    Api {
        world,
        app: router(health, state),
        file,
        versions,
    }
}

async fn seed_file(world: &FakeWorld, parent: &Node, count: u32) -> (Node, Vec<Version>) {
    let at = world.clock.now();
    let new = NewNode {
        id: NodeId::from_uuid(world.ids.next()),
        kind: NodeKind::File,
        name: NodeName::parse("report.txt").unwrap(),
        created_by: SubjectId::new("alice"),
        at,
    };
    let mut node = Node::child_of(parent, new, world.services.settings.max_depth).unwrap();
    let mut tx = world.uow.begin().await.unwrap();
    tx.tree().insert(&node).await.unwrap();
    let mut versions = Vec::new();
    for number in 1..=count {
        let version = Version {
            id: VersionId::from_uuid(world.ids.next()),
            tenant: world.tenant(),
            node: node.id,
            number,
            blob: seed_blob(world, tx.as_mut()).await,
            size: u64::from(number) * 10,
            mime_type: "text/plain".into(),
            label: None,
            keep_forever: false,
            created_by: SubjectId::new("alice"),
            created_at: at,
        };
        tx.versions().insert(&version).await.unwrap();
        versions.push(version);
    }
    node.current_version = versions.last().map(|v| v.id);
    tx.tree().update(&node).await.unwrap();
    tx.commit().await.unwrap();
    (node, versions)
}

async fn seed_blob(world: &FakeWorld, tx: &mut dyn Tx) -> BlobId {
    let id = BlobId::from_uuid(world.ids.next());
    let blob = Blob {
        id,
        tenant: world.tenant(),
        locator: None,
        object_key: format!("t/x/{id}"),
        size: 10,
        refcount: 1,
        wrapped_dek: Some(vec![1; 40]),
        kek_version: KekVersion(1),
        cipher: Cipher::XChaCha20Poly1305,
        segment_size: 1 << 20,
        confidential: true,
        state: BlobState::Active,
        created_at: world.clock.now(),
    };
    tx.blobs().insert_or_get(&blob).await.unwrap();
    id
}

impl Api {
    fn versions_path(&self) -> String {
        format!("/v1/files/{}/versions", self.file.id)
    }

    fn version_path(&self, number: usize) -> String {
        format!("{}/{}", self.versions_path(), self.versions[number - 1].id)
    }

    async fn call(
        &self,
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
            Some(b) => builder
                .header("content-type", "application/json")
                .body(Body::from(b.to_string())),
            None => builder.body(Body::empty()),
        }
        .unwrap();
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn numbers(&self, token: &str) -> Vec<u64> {
        let (status, body) = self
            .call(Method::GET, &self.versions_path(), token, None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["versions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["number"].as_u64().unwrap())
            .collect()
    }

    async fn refcount(&self, blob: BlobId) -> u64 {
        self.world.uow.state().await.blobs.blobs[&blob].refcount
    }
}

#[tokio::test]
async fn lists_versions_newest_first_with_size_author_time_and_current_flag() {
    let api = api().await;
    let (status, body) = api
        .call(Method::GET, &api.versions_path(), READER, None)
        .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    let versions = body["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 3);
    let newest = &versions[0];
    assert_eq!(newest["number"], 3);
    assert_eq!(newest["id"], api.versions[2].id.to_string());
    assert_eq!(newest["fileId"], api.file.id.to_string());
    assert_eq!(newest["size"], 30);
    assert_eq!(newest["createdBy"], "alice");
    assert!(newest["createdAt"].is_string());
    assert_eq!(newest["current"], true);
    assert_eq!(versions[1]["current"], false);
    assert!(body.get("nextPageToken").is_none());
}

#[tokio::test]
async fn pages_with_signed_tokens_bound_to_the_file() {
    let api = api().await;
    let path = format!("{}?pageSize=2", api.versions_path());
    let (status, body) = api.call(Method::GET, &path, ALICE, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["versions"].as_array().unwrap().len(), 2);
    let token = body["nextPageToken"].as_str().unwrap().to_owned();

    let next = format!("{}?pageSize=2&pageToken={token}", api.versions_path());
    let (status, body) = api.call(Method::GET, &next, ALICE, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["versions"][0]["number"], 1);
    assert!(body.get("nextPageToken").is_none());

    // The token only verifies for the listing that issued it.
    let other = format!(
        "/v1/files/{}/versions?pageToken={token}",
        api.file.parent.unwrap()
    );
    let (status, body) = api.call(Method::GET, &other, ALICE, None).await;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("invalid_request"))
    );
}

#[tokio::test]
async fn without_access_every_operation_is_not_found() {
    let api = api().await;
    let one = api.version_path(1);
    let restore = format!("{one}/restore");
    for token in [OUTSIDER, EVE] {
        let cases = [
            (Method::GET, api.versions_path(), None),
            (Method::GET, one.clone(), None),
            (Method::PATCH, one.clone(), Some(json!({"label": "x"}))),
            (Method::POST, restore.clone(), None),
            (Method::DELETE, one.clone(), None),
        ];
        for (method, path, body) in cases {
            let label = format!("{method} {path}");
            let (status, body) = api.call(method, &path, token, body).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{label}: {body}");
            assert_eq!(body["code"], "not_found", "{label}");
        }
    }
    assert_eq!(api.world.uow.state().await.versions.versions.len(), 3);
}

#[tokio::test]
async fn gets_one_version_and_404s_a_version_of_another_file() {
    let api = api().await;
    let (status, body) = api
        .call(Method::GET, &api.version_path(1), READER, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (body["number"].as_u64(), body["current"].as_bool()),
        (Some(1), Some(false))
    );

    let foreign = format!(
        "/v1/files/{}/versions/{}",
        api.file.parent.unwrap(),
        api.versions[0].id
    );
    let (status, _) = api.call(Method::GET, &foreign, ALICE, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn labels_and_keeps_a_version_forever() {
    let api = api().await;
    let (status, body) = api
        .call(
            Method::PATCH,
            &api.version_path(2),
            BOB,
            Some(json!({"label": "signed", "keepForever": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (body["label"].as_str(), body["keepForever"].as_bool()),
        (Some("signed"), Some(true))
    );

    let (_, list) = api
        .call(Method::GET, &api.versions_path(), ALICE, None)
        .await;
    assert_eq!(list["versions"][1]["label"], "signed");

    let (status, body) = api
        .call(
            Method::PATCH,
            &api.version_path(2),
            BOB,
            Some(json!({"label": ""})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["label"].is_null());
    assert_eq!(body["keepForever"], true);
    assert_eq!(
        api.world
            .uow
            .events_of(EventKind::VersionUpdated)
            .await
            .len(),
        2
    );
}

#[tokio::test]
async fn a_label_that_is_too_long_is_a_400() {
    let api = api().await;
    let (status, body) = api
        .call(
            Method::PATCH,
            &api.version_path(1),
            ALICE,
            Some(json!({"label": "x".repeat(256)})),
        )
        .await;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("invalid_request"))
    );
}

#[tokio::test]
async fn a_reader_cannot_label_restore_or_delete() {
    let api = api().await;
    let one = api.version_path(1);
    let cases = [
        (Method::PATCH, one.clone(), Some(json!({"label": "x"}))),
        (Method::POST, format!("{one}/restore"), None),
        (Method::DELETE, one.clone(), None),
    ];
    for (method, path, body) in cases {
        let label = format!("{method} {path}");
        let (status, body) = api.call(method, &path, READER, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{label}: {body}");
        assert_eq!(body["code"], "forbidden", "{label}");
    }
}

#[tokio::test]
async fn read_scope_cannot_change_versions() {
    let api = api().await;
    let (status, body) = api
        .call(
            Method::POST,
            &format!("{}/restore", api.version_path(1)),
            READ_SCOPE,
            None,
        )
        .await;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("insufficient_scope"))
    );
}

#[tokio::test]
async fn restoring_version_one_makes_a_fourth_current_version() {
    let api = api().await;
    let (status, body) = api
        .call(
            Method::POST,
            &format!("{}/restore", api.version_path(1)),
            BOB,
            None,
        )
        .await;

    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["number"], 4);
    assert_eq!(body["current"], true);
    assert_eq!(body["size"], 10);
    assert_eq!(body["createdBy"], "bob");
    assert_eq!(api.numbers(ALICE).await, [4, 3, 2, 1]);
    assert_eq!(api.refcount(api.versions[0].blob).await, 2);
    let node = &api.world.uow.state().await.tree.nodes[&api.file.id];
    assert_eq!(
        node.current_version.map(|v| v.to_string()),
        body["id"].as_str().map(str::to_owned)
    );
    let events = api.world.uow.events_of(EventKind::VersionCreated).await;
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].payload["restored_from"],
        api.versions[0].id.to_string()
    );
}

#[tokio::test]
async fn deleting_the_current_version_is_a_409() {
    let api = api().await;
    let (status, body) = api
        .call(Method::DELETE, &api.version_path(3), ALICE, None)
        .await;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::CONFLICT, Some("conflict"))
    );
    assert_eq!(api.numbers(ALICE).await, [3, 2, 1]);
}

#[tokio::test]
async fn deleting_needs_manage_access_and_releases_the_blob() {
    let api = api().await;
    let (status, body) = api
        .call(Method::DELETE, &api.version_path(1), BOB, None)
        .await;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("forbidden"))
    );

    let (status, _) = api
        .call(Method::DELETE, &api.version_path(1), ALICE, None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(api.numbers(ALICE).await, [3, 2]);
    assert_eq!(api.refcount(api.versions[0].blob).await, 0);
    let (status, _) = api
        .call(Method::GET, &api.version_path(1), ALICE, None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        api.world
            .uow
            .events_of(EventKind::VersionDeleted)
            .await
            .len(),
        1
    );
}
