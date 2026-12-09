//! A file's storage state over HTTP (`GET /v1/files/{fileId}/storage`; task 2.4, decision C2
//! of phase 6), over the in-memory fakes: readers see the RustFS copy and the IPFS pins,
//! non-readers get 404, and after a blob shred both report `shredded`.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::tenancy::TenantRouter;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::jobs::JobHandler;
use rustdrive_application::usecases::download::testing::provision_keys;
use rustdrive_application::usecases::ipfs::pin::{self, IpfsJobPorts, PinJob};
use rustdrive_application::usecases::keys::{self, ShredTarget};
use rustdrive_application::usecases::upload::testing::upload_bytes;
use rustdrive_domain::{Access, Node, Permission};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::Value;
use tower::ServiceExt;

const ALICE: &str = "alice-token";
const BOB: &str = "bob-token";
const CAROL: &str = "carol-token";
const READ_ONLY_TOKEN: &str = "bob-without-read-scope";

struct Api {
    world: FakeWorld,
    app: axum::Router,
    file: Node,
}

/// alice's file `report.pdf`, readable by bob, not by carol.
async fn api() -> Api {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    let auth = FakeAuthenticator::default();
    let mut alice = world.ctx("alice");
    alice.permissions.insert(Permission::PinIpfs);
    auth.insert(ALICE, alice);
    auth.insert(BOB, world.ctx("bob"));
    auth.insert(CAROL, world.ctx("carol"));
    let mut no_read = world.ctx("bob");
    no_read.scopes.clear();
    auth.insert(READ_ONLY_TOKEN, no_read);
    let (drive, root) = world.personal_drive("alice").await;
    world.authz.grant_drive("bob", drive.id, Access::Read);
    let file = upload_bytes(
        &world,
        &world.ctx("alice"),
        root.id,
        "report.pdf",
        b"report",
    )
    .await
    .node;
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services.clone())),
    };
    let app = rustdrive_http::publishing::layer(router(health, state), world.publishing());
    Api { world, app, file }
}

impl Api {
    async fn call(&self, method: Method, path: &str, bearer: &str) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {bearer}"))
            .body(Body::empty())
            .unwrap();
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn storage(&self, bearer: &str) -> (StatusCode, Value) {
        let path = format!("/v1/files/{}/storage", self.file.id);
        self.call(Method::GET, &path, bearer).await
    }

    /// alice pins the file and the worker completes the pin.
    async fn pin(&self) {
        let path = format!("/v1/files/{}/ipfs/pin", self.file.id);
        let (status, body) = self.call(Method::POST, &path, ALICE).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let s = &self.world.services;
        let ports = IpfsJobPorts {
            uow: s.uow.clone(),
            blobs: s.blobs.clone(),
            keys: s.keys.clone(),
            clock: s.clock.clone(),
            ids: s.ids.clone(),
            publishing: self.world.publishing(),
        };
        let state = self.world.uow.state().await;
        for job in state.jobs.jobs.values().filter(|j| j.kind == pin::KIND) {
            PinJob::new(ports.clone()).run(job).await.unwrap();
        }
    }
}

#[tokio::test]
async fn readers_see_the_rustfs_copy_and_the_pins() {
    let api = api().await;
    let (status, body) = api.storage(BOB).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["fileId"], api.file.id.to_string());
    assert_eq!(
        body["versionId"],
        api.file.current_version.unwrap().to_string()
    );
    assert_eq!(body["rustfs"]["present"], true);
    assert_eq!(body["rustfs"]["shredded"], false);
    assert_eq!(body["ipfs"], Value::Array(Vec::new()));
    assert_eq!(body["arweave"], Value::Array(Vec::new()));

    api.pin().await;
    let (_, body) = api.storage(BOB).await;
    let pin = &body["ipfs"][0];
    assert_eq!(pin["state"], "pinned", "{body}");
    assert!(pin["cid"].as_str().unwrap().starts_with("bafk"));
    assert_eq!(pin["shredded"], false);
}

#[tokio::test]
async fn non_readers_get_404_and_the_read_scope_is_required() {
    let api = api().await;
    let (status, body) = api.storage(CAROL).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = api.storage(READ_ONLY_TOKEN).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "insufficient_scope");
    let missing = "/v1/files/00000000-0000-0000-0000-00000000beef/storage";
    let (status, _) = api.call(Method::GET, missing, ALICE).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_shredded_blob_reports_shredded_everywhere() {
    let api = api().await;
    api.pin().await;
    let mut admin = api.world.admin_ctx("root");
    admin.permissions.insert(Permission::AdminKeys);
    let target = ShredTarget::Blob {
        version: api.file.current_version.unwrap(),
    };
    keys::shred(&api.world.services, &admin, target)
        .await
        .unwrap();
    let (status, body) = api.storage(BOB).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["rustfs"]["present"], false);
    assert_eq!(body["rustfs"]["shredded"], true);
    assert_eq!(body["ipfs"][0]["shredded"], true);
    // The pin stays recorded: the ciphertext on IPFS exists but can no longer be decrypted.
    assert_eq!(body["ipfs"][0]["state"], "pinned");
}
