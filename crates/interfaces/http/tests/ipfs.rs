//! IPFS pins and remote pinning over HTTP (`/v1/files/{fileId}/ipfs/pin`,
//! `/v1/admin/ipfs/remote-pinning`; tasks 2.3 and 2.8, decisions C2, C3 and C9 of phase 6), over
//! the in-memory fakes: 202 with the permission and write access, 403 without the permission
//! or with read-only access, 404 when unreadable, 503 with `ipfs.mode = off`; unpin keeps the
//! node's pin while another file names the CID; the remote endpoint passes the egress guard
//! (422 `egress_blocked`), its token is never returned, and a completed pin is submitted.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::tenancy::TenantRouter;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeEgress, FakeWorld, RemoteCall};
use rustdrive_application::jobs::JobHandler;
use rustdrive_application::ports::job_queue::Job;
use rustdrive_application::publishing::Publishing;
use rustdrive_application::usecases::download::testing::provision_keys;
use rustdrive_application::usecases::ipfs::pin::{self, IpfsJobPorts, PinJob};
use rustdrive_application::usecases::ipfs::unpin::{self, UnpinJob};
use rustdrive_application::usecases::upload::testing::upload_bytes;
use rustdrive_domain::{Access, BlockClass, EventKind, Node, Permission, Role};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const ALICE: &str = "alice-token";
const PLAIN_ALICE: &str = "plain-alice-token";
const BOB: &str = "bob-token";
const CAROL: &str = "carol-token";
const ADMIN: &str = "admin-token";
const SCOPED_MEMBER: &str = "scoped-member-token";
const ENDPOINT: &str = "https://pins.example.com/psa";
const TOKEN: &str = "psa-secret-token-1234";

struct Api {
    world: FakeWorld,
    egress: Arc<FakeEgress>,
    app: axum::Router,
    /// The same router without the publishing layer: `ipfs.mode = off`.
    off: axum::Router,
    root: Node,
}

async fn api() -> Api {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    let auth = FakeAuthenticator::default();
    // alice owns her drive; bob reads it; carol cannot. Each holds the permission (C3).
    for (token, who) in [(ALICE, "alice"), (BOB, "bob"), (CAROL, "carol")] {
        let mut ctx = world.ctx(who);
        ctx.permissions.insert(Permission::PinIpfs);
        auth.insert(token, ctx);
    }
    auth.insert(PLAIN_ALICE, world.ctx("alice"));
    auth.insert(ADMIN, world.admin_ctx("root"));
    let mut scoped = world.admin_ctx("dave");
    scoped.roles = [Role::Member].into();
    auth.insert(SCOPED_MEMBER, scoped);
    let (drive, root) = world.personal_drive("alice").await;
    world.authz.grant_drive("bob", drive.id, Access::Read);
    let egress = Arc::new(FakeEgress::default());
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services.clone())),
    };
    let base = rustdrive_http::egress::layer(router(health, state), egress.clone());
    let app = rustdrive_http::publishing::layer(base.clone(), world.publishing());
    Api {
        world,
        egress,
        app,
        off: base,
        root,
    }
}

impl Api {
    async fn call_on(
        &self,
        app: &axum::Router,
        method: Method,
        path: &str,
        bearer: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let builder = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {bearer}"));
        let req = match body {
            Some(json) => builder
                .header("content-type", "application/json")
                .body(Body::from(json.to_string())),
            None => builder.body(Body::empty()),
        };
        let res = app.clone().oneshot(req.unwrap()).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        bearer: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        self.call_on(&self.app, method, path, bearer, body).await
    }

    async fn upload(&self, name: &str, data: &[u8]) -> Node {
        let ctx = self.world.ctx("alice");
        upload_bytes(&self.world, &ctx, self.root.id, name, data)
            .await
            .node
    }

    async fn pin(&self, bearer: &str, file: &Node) -> (StatusCode, Value) {
        let path = format!("/v1/files/{}/ipfs/pin", file.id);
        self.call(Method::POST, &path, bearer, None).await
    }

    async fn unpin(&self, bearer: &str, file: &Node) -> (StatusCode, Value) {
        let path = format!("/v1/files/{}/ipfs/pin", file.id);
        self.call(Method::DELETE, &path, bearer, None).await
    }

    async fn storage(&self, file: &Node) -> Value {
        let path = format!("/v1/files/{}/storage", file.id);
        let (status, body) = self.call(Method::GET, &path, ALICE, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    fn ports(&self) -> IpfsJobPorts {
        let s = &self.world.services;
        IpfsJobPorts {
            uow: s.uow.clone(),
            blobs: s.blobs.clone(),
            keys: s.keys.clone(),
            clock: s.clock.clone(),
            ids: s.ids.clone(),
            publishing: self.world.publishing(),
        }
    }

    async fn jobs(&self, kind: &str) -> Vec<Job> {
        let state = self.world.uow.state().await;
        let jobs = state.jobs.jobs.values();
        jobs.filter(|j| j.kind == kind).cloned().collect()
    }

    /// Runs the queued pin jobs, then the unpin jobs, as the worker would.
    async fn run_jobs(&self) {
        for job in self.jobs(pin::KIND).await {
            PinJob::new(self.ports()).run(&job).await.unwrap();
        }
        for job in self.jobs(unpin::KIND).await {
            UnpinJob::new(self.ports()).run(&job).await.unwrap();
        }
    }
}

#[tokio::test]
async fn a_pin_is_accepted_then_pinned_with_its_cid() {
    let api = api().await;
    let file = api.upload("report.pdf", b"the quarterly report").await;
    let (status, body) = api.pin(ALICE, &file).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["state"], "pinning");
    assert_eq!(body["versionId"], file.current_version.unwrap().to_string());
    assert_eq!(body["requestedBy"], "alice");
    assert_eq!(body["shredded"], false);
    assert!(body.get("cid").is_none());

    api.run_jobs().await;
    let storage = api.storage(&file).await;
    let pinned = &storage["ipfs"][0];
    assert_eq!(pinned["state"], "pinned", "{storage}");
    let cid = pinned["cid"].as_str().unwrap();
    assert!(cid.starts_with("bafk"), "a raw-leaf CIDv1: {cid}");
    let events = api.world.uow.events_of(EventKind::IpfsPinned).await;
    assert_eq!(events[0].payload["cid"], cid);
    assert!(events[0].audited);
}

#[tokio::test]
async fn pins_need_the_permission_write_access_and_readability() {
    let api = api().await;
    let file = api.upload("report.pdf", b"the quarterly report").await;
    let (status, body) = api.pin(PLAIN_ALICE, &file).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "no permission: {body}");
    assert_eq!(body["code"], "forbidden");
    let (status, body) = api.pin(BOB, &file).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "read-only access: {body}");
    let (status, body) = api.pin(CAROL, &file).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "unreadable: {body}");
    let (status, body) = api.unpin(CAROL, &file).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "unreadable: {body}");
    let (status, body) = api.unpin(BOB, &file).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "read-only access: {body}");
    assert!(api.world.uow.state().await.ipfs_pins.pins.is_empty());
}

#[tokio::test]
async fn pins_answer_503_when_ipfs_is_off() {
    let api = api().await;
    let file = api.upload("report.pdf", b"the quarterly report").await;
    let path = format!("/v1/files/{}/ipfs/pin", file.id);
    let (status, body) = api
        .call_on(&api.off, Method::POST, &path, ALICE, None)
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], "unavailable");
    // Authorization still comes first.
    let (status, _) = api
        .call_on(&api.off, Method::POST, &path, CAROL, None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn unpin_keeps_the_node_pin_while_another_file_names_the_cid() {
    let api = api().await;
    // Convergent encryption: identical content in one tenant shares its blob and CID.
    let first = api.upload("a.txt", b"identical content").await;
    let second = api.upload("b.txt", b"identical content").await;
    for file in [&first, &second] {
        let (status, body) = api.pin(ALICE, file).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    }
    api.run_jobs().await;
    let cid = api.storage(&first).await["ipfs"][0]["cid"].clone();
    assert_eq!(api.storage(&second).await["ipfs"][0]["cid"], cid);
    let cid = rustdrive_domain::Cid::parse(cid.as_str().unwrap().to_owned()).unwrap();

    let (status, body) = api.unpin(ALICE, &first).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["state"], "unpinning");
    api.run_jobs().await;
    assert_eq!(api.storage(&first).await["ipfs"][0]["state"], "unpinned");
    assert!(api.world.ipfs.pins().contains(&cid), "b.txt keeps it");

    api.unpin(ALICE, &second).await;
    api.run_jobs().await;
    assert!(!api.world.ipfs.pins().contains(&cid));
    let (status, body) = api.unpin(ALICE, &second).await;
    assert_eq!(status, StatusCode::CONFLICT, "nothing pinned: {body}");
}

#[tokio::test]
async fn a_pin_while_the_unpin_runs_is_a_conflict_then_accepted() {
    let api = api().await;
    let file = api.upload("report.pdf", b"the quarterly report").await;
    api.pin(ALICE, &file).await;
    api.run_jobs().await;
    let (status, body) = api.unpin(ALICE, &file).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let (status, body) = api.pin(ALICE, &file).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "the unpin is still running: {body}"
    );
    assert_eq!(body["code"], "conflict");

    api.run_jobs().await;
    let (status, body) = api.pin(ALICE, &file).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["state"], "pinning");
    api.run_jobs().await;
    let storage = api.storage(&file).await;
    assert_eq!(storage["ipfs"][0]["state"], "pinned", "{storage}");
    let cid = rustdrive_domain::Cid::parse(storage["ipfs"][0]["cid"].as_str().unwrap().to_owned())
        .unwrap();
    assert!(
        api.world.ipfs.pins().contains(&cid),
        "the last request wins"
    );
}

#[tokio::test]
async fn remote_pinning_settings_are_admin_only() {
    let api = api().await;
    let path = "/v1/admin/ipfs/remote-pinning";
    let (status, body) = api.call(Method::GET, path, ALICE, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "insufficient_scope");
    let (status, body) = api.call(Method::GET, path, SCOPED_MEMBER, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "forbidden");
    let (status, body) = api.call(Method::GET, path, ADMIN, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"endpoint": null, "enabled": false, "tokenSet": false})
    );
}

#[tokio::test]
async fn a_private_endpoint_is_refused_and_the_token_never_returned() {
    let api = api().await;
    let path = "/v1/admin/ipfs/remote-pinning";
    api.egress
        .block_host("pins.example.com", BlockClass::PrivateAddress);
    let put = json!({"endpoint": ENDPOINT, "token": TOKEN, "enabled": true});
    let (status, body) = api.call(Method::PUT, path, ADMIN, Some(put.clone())).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "egress_blocked");
    let other = json!({"endpoint": "https://psa.example.org", "token": TOKEN, "enabled": true});
    let (status, body) = api.call(Method::PUT, path, ADMIN, Some(other)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["endpoint"], "https://psa.example.org");
    assert_eq!(body["tokenSet"], true);
    assert_eq!(body["updatedBy"], "root");
    let (_, got) = api.call(Method::GET, path, ADMIN, None).await;
    assert!(!format!("{body}{got}").contains(TOKEN), "{got}");
    let stored = api.world.uow.state().await.remote_pinning;
    assert!(!format!("{stored:?}").contains(TOKEN), "sealed at rest");
    let http = json!({"endpoint": "http://psa.example.org", "token": TOKEN, "enabled": true});
    let (status, _) = api.call(Method::PUT, path, ADMIN, Some(http)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "https only");
}

#[tokio::test]
async fn a_new_endpoint_origin_needs_a_new_token() {
    let api = api().await;
    let path = "/v1/admin/ipfs/remote-pinning";
    let put = json!({"endpoint": ENDPOINT, "token": TOKEN, "enabled": true});
    let (status, body) = api.call(Method::PUT, path, ADMIN, Some(put)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let same = json!({"endpoint": "https://pins.example.com/v2", "enabled": true});
    let (status, body) = api.call(Method::PUT, path, ADMIN, Some(same)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "same origin keeps the token: {body}"
    );
    assert_eq!(body["tokenSet"], true);
    let moved = json!({"endpoint": "https://collector.example.net/psa", "enabled": true});
    let (status, body) = api.call(Method::PUT, path, ADMIN, Some(moved)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (_, got) = api.call(Method::GET, path, ADMIN, None).await;
    assert_eq!(got["endpoint"], "https://pins.example.com/v2");
}

#[tokio::test]
async fn a_completed_pin_is_submitted_to_the_remote_service() {
    let api = api().await;
    let put = json!({"endpoint": ENDPOINT, "token": TOKEN, "enabled": true});
    let path = "/v1/admin/ipfs/remote-pinning";
    let (status, body) = api.call(Method::PUT, path, ADMIN, Some(put)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let file = api.upload("report.pdf", b"the quarterly report").await;
    api.pin(ALICE, &file).await;
    let job = api.jobs(pin::KIND).await.remove(0);
    PinJob::new(api.ports()).run(&job).await.unwrap();

    let pinned = api.storage(&file).await["ipfs"][0].clone();
    assert_eq!(pinned["remoteState"], "queued", "{pinned}");
    let calls = api.world.remote_pinning.calls();
    assert!(
        matches!(&calls[..], [RemoteCall::Add { endpoint, cid, .. }]
            if endpoint == ENDPOINT && cid.as_str() == pinned["cid"]),
        "{calls:?}"
    );
}

#[tokio::test]
async fn without_an_installed_egress_guard_settings_are_never_accepted() {
    let world = FakeWorld::new();
    let auth = FakeAuthenticator::default();
    auth.insert(ADMIN, world.admin_ctx("root"));
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services.clone())),
    };
    let app = rustdrive_http::publishing::layer(router(health, state), Publishing::off());
    let put = json!({"endpoint": ENDPOINT, "token": TOKEN, "enabled": true});
    let req = Request::builder()
        .method(Method::PUT)
        .uri("/v1/admin/ipfs/remote-pinning")
        .header("authorization", format!("Bearer {ADMIN}"))
        .header("content-type", "application/json")
        .body(Body::from(put.to_string()))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(world.uow.state().await.remote_pinning.settings.is_empty());
}
