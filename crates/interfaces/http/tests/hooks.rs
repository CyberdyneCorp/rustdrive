//! Hook administration over HTTP (`/v1/hooks`, `/v1/hook-bindings`; tasks 5.2 and 5.5,
//! decisions C7, C12 and C19 of phase 5), over the in-memory fakes: components are validated
//! by the runner (`FakeHooks`) before anything is stored, a dry run writes only its run row,
//! rebinding is the rollback path, and every lifecycle change is an audited event. Every route
//! needs `rustdrive:admin` and `drive.admin.hooks`.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::tenancy::TenantRouter;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::ports::hook_runner::{NoHooksRole, supported_component};
use rustdrive_application::ports::{ComponentInfo, HookHost, HookRun, HookRunner, RunReport};
use rustdrive_application::usecases::upload::testing::provision_keys;
use rustdrive_application::{AppError, RequestContext, Services};
use rustdrive_domain::{EventKind, HookComponentId, Node, Scope};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const ADMIN: &str = "admin-token";
/// The admin scope without `drive.admin.hooks`.
const SCOPED_MEMBER: &str = "scoped-member-token";
/// Read and write scopes only.
const MEMBER: &str = "member-token";
const UNKNOWN: &str = "00000000-0000-0000-0000-00000000beef";

/// Accepts every run, recording the component version that ran.
#[derive(Debug, Default)]
struct Recorder(Mutex<Vec<HookComponentId>>);

#[async_trait]
impl HookRunner for Recorder {
    async fn validate(&self, _wasm: &[u8]) -> Result<ComponentInfo, AppError> {
        Ok(supported_component())
    }

    async fn run(&self, run: HookRun, _host: &dyn HookHost) -> Result<RunReport, AppError> {
        self.0.lock().unwrap().push(run.component);
        Ok(RunReport::no_op(run.trigger))
    }
}

struct Api {
    world: FakeWorld,
    app: axum::Router,
    /// The admin's shared drive root.
    ops: Node,
    /// Bob's personal drive root, which the admin cannot read.
    unreadable: Node,
}

async fn api() -> Api {
    let world = FakeWorld::new();
    let services = world.services.clone();
    api_with(world, services).await
}

async fn api_with(world: FakeWorld, services: Services) -> Api {
    provision_keys(&world).await;
    let auth = FakeAuthenticator::default();
    auth.insert(ADMIN, world.admin_ctx("root"));
    let mut scoped = world.ctx("alice");
    scoped.scopes.insert(Scope::Admin);
    auth.insert(SCOPED_MEMBER, scoped);
    auth.insert(MEMBER, world.ctx("alice"));
    let (_, ops) = world.shared_drive("Ops", "root").await;
    let (_, unreadable) = world.personal_drive("bob").await;
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(services)),
    };
    Api {
        app: router(health, state),
        world,
        ops,
        unreadable,
    }
}

enum Payload {
    None,
    Json(Value),
    Bytes(&'static str, Vec<u8>),
}

impl Api {
    async fn send(
        &self,
        method: Method,
        path: &str,
        bearer: Option<&str>,
        payload: Payload,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder().method(method).uri(path);
        if let Some(bearer) = bearer {
            builder = builder.header("authorization", format!("Bearer {bearer}"));
        }
        let req = match payload {
            Payload::None => builder.body(Body::empty()),
            Payload::Json(json) => builder
                .header("content-type", "application/json")
                .body(Body::from(json.to_string())),
            Payload::Bytes(content_type, bytes) => builder
                .header("content-type", content_type)
                .body(Body::from(bytes)),
        };
        let res = self.app.clone().oneshot(req.unwrap()).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn get(&self, path: &str) -> (StatusCode, Value) {
        self.send(Method::GET, path, Some(ADMIN), Payload::None)
            .await
    }

    async fn upload_as(&self, bearer: &str, name: &str) -> (StatusCode, Value) {
        let wasm = format!("\0asm {name}").into_bytes();
        let path = format!("/v1/hooks?name={name}");
        let body = Payload::Bytes("application/wasm", wasm);
        self.send(Method::POST, &path, Some(bearer), body).await
    }

    /// Uploads `name`'s next version; returns its ID.
    async fn upload(&self, name: &str) -> String {
        let (status, body) = self.upload_as(ADMIN, name).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["id"].as_str().unwrap().to_owned()
    }

    async fn bind(&self, body: Value) -> (StatusCode, Value) {
        let payload = Payload::Json(body);
        self.send(Method::POST, "/v1/hook-bindings", Some(ADMIN), payload)
            .await
    }

    async fn patch(&self, binding: &str, body: Value) -> (StatusCode, Value) {
        let path = format!("/v1/hook-bindings/{binding}");
        self.send(Method::PATCH, &path, Some(ADMIN), Payload::Json(body))
            .await
    }

    async fn upload_file(&self, name: &str) -> StatusCode {
        let path = format!(
            "/v1/files?uploadType=media&name={name}&parentId={}",
            self.ops.id
        );
        let body = Payload::Bytes("text/plain", b"hello".to_vec());
        self.send(Method::POST, &path, Some(ADMIN), body).await.0
    }

    async fn components(&self) -> usize {
        self.world
            .uow
            .state()
            .await
            .hook_components
            .components
            .len()
    }
}

/// Every hook operation with a well-formed request.
fn operations(ops: &Node) -> Vec<(Method, String, Payload)> {
    let binding = json!({"componentId": UNKNOWN, "trigger": "pre_commit",
        "filter": {"folderId": ops.id.to_string()}});
    vec![
        (
            Method::POST,
            "/v1/hooks?name=probe".into(),
            Payload::Bytes("application/wasm", b"\0asm".to_vec()),
        ),
        (Method::GET, "/v1/hooks".into(), Payload::None),
        (Method::GET, format!("/v1/hooks/{UNKNOWN}"), Payload::None),
        (
            Method::POST,
            format!("/v1/hooks/{UNKNOWN}/test?name=a.txt"),
            Payload::Bytes("text/plain", b"x".to_vec()),
        ),
        (
            Method::GET,
            format!("/v1/hooks/{UNKNOWN}/runs"),
            Payload::None,
        ),
        (Method::GET, "/v1/hook-bindings".into(), Payload::None),
        (
            Method::POST,
            "/v1/hook-bindings".into(),
            Payload::Json(binding),
        ),
        (
            Method::PATCH,
            format!("/v1/hook-bindings/{UNKNOWN}"),
            Payload::Json(json!({"enabled": true})),
        ),
        (
            Method::DELETE,
            format!("/v1/hook-bindings/{UNKNOWN}"),
            Payload::None,
        ),
    ]
}

#[tokio::test]
async fn every_route_needs_the_admin_scope_and_the_hooks_permission() {
    let api = api().await;
    for (method, path, payload) in operations(&api.ops) {
        let (status, body) = api.send(method.clone(), &path, None, Payload::None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
        assert_eq!(body["code"], "unauthenticated");
        let (status, body) = api
            .send(method.clone(), &path, Some(MEMBER), Payload::None)
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
        assert_eq!(body["code"], "insufficient_scope", "{method} {path}");
        let (status, body) = api
            .send(method.clone(), &path, Some(SCOPED_MEMBER), payload)
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
        assert_eq!(body["code"], "forbidden", "{method} {path}");
    }
    assert_eq!(api.components().await, 0, "nothing is stored");
    let denials = api.world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denials.len(), 9, "each refusal is audited");
    assert!(
        denials
            .iter()
            .all(|e| e.payload["needed"] == "drive.admin.hooks")
    );
}

#[tokio::test]
async fn an_admin_uploads_versions_and_reads_them() {
    let api = api().await;
    let (status, first) = api.upload_as(ADMIN, "exif_extractor").await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    assert_eq!(first["name"], "exif_extractor");
    assert_eq!(first["version"], 1);
    assert_eq!(first["state"], "staged");
    assert_eq!(first["witVersion"], "0.1.0");
    assert_eq!(first["sha256"].as_str().unwrap().len(), 64);
    assert_eq!(first["createdBy"], "root");
    let (_, second) = api.upload_as(ADMIN, "exif_extractor").await;
    assert_eq!(second["version"], 2);
    assert_ne!(first["id"], second["id"]);

    let (status, list) = api.get("/v1/hooks?pageSize=1").await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["components"][0]["id"], first["id"]);
    let token = list["nextPageToken"].as_str().unwrap();
    let (_, rest) = api
        .get(&format!("/v1/hooks?pageSize=1&pageToken={token}"))
        .await;
    assert_eq!(rest["components"][0]["id"], second["id"]);
    assert!(rest.get("nextPageToken").is_none());

    let id = first["id"].as_str().unwrap();
    let (status, one) = api.get(&format!("/v1/hooks/{id}")).await;
    assert_eq!((status, &one), (StatusCode::OK, &first));
    let (status, missing) = api.get(&format!("/v1/hooks/{UNKNOWN}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
    let (status, bad) = api.upload_as(ADMIN, "Exif").await;
    assert_eq!(
        (status, &bad["code"]),
        (StatusCode::BAD_REQUEST, &json!("invalid_request"))
    );
}

#[tokio::test]
async fn an_invalid_component_is_422_with_the_mismatch_and_nothing_is_stored() {
    let api = api().await;
    api.world
        .hooks
        .invalid_with("world `upload-hook` lacks export `post-commit`");
    let (status, body) = api.upload_as(ADMIN, "probe").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_component");
    assert_eq!(
        body["mismatch"],
        "world `upload-hook` lacks export `post-commit`"
    );
    assert_eq!(api.components().await, 0);
    assert_eq!(
        api.world.uow.events_of(EventKind::HookUploaded).await.len(),
        0
    );
}

#[tokio::test]
async fn without_a_hooks_role_uploads_are_503_and_oversized_components_413() {
    let world = FakeWorld::new();
    let mut services = world.services.clone();
    services.hooks = Arc::new(NoHooksRole);
    services.settings.hooks.max_component_bytes = 16;
    let api = api_with(world, services).await;
    let (status, body) = api.upload_as(ADMIN, "probe").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    let body = Payload::Bytes("application/wasm", vec![0; 17]);
    let (status, err) = api
        .send(Method::POST, "/v1/hooks?name=probe", Some(ADMIN), body)
        .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{err}");
    assert_eq!(api.components().await, 0);
}

#[tokio::test]
async fn a_dry_run_shows_the_verdict_and_writes_only_its_run_row() {
    let api = api().await;
    let id = api.upload("reject_executables").await;
    api.world.hooks.reject_with("executables are not allowed");
    let events = api.world.uow.state().await.events.events.len();
    let nodes = api.world.uow.state().await.tree.nodes.len();

    let path = format!("/v1/hooks/{id}/test?name=a.out&mimeType=application/x-executable");
    let elf = Payload::Bytes("application/octet-stream", b"\x7fELF\x02".to_vec());
    let (status, result) = api.send(Method::POST, &path, Some(ADMIN), elf).await;

    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["preCommit"]["outcome"], "rejected");
    assert_eq!(result["preCommit"]["reason"], "executables are not allowed");
    assert!(result.get("postCommit").is_none());
    let state = api.world.uow.state().await;
    assert_eq!(state.events.events.len(), events, "no event");
    assert_eq!(state.tree.nodes.len(), nodes, "no node");
    assert_eq!(state.hook_runs.runs.len(), 1, "one run row");
    drop(state);

    let (status, runs) = api.get(&format!("/v1/hooks/{id}/runs")).await;
    assert_eq!(status, StatusCode::OK, "{runs}");
    let run = &runs["runs"][0];
    assert_eq!(run["trigger"], "test");
    assert_eq!(run["outcome"], "rejected");
    assert_eq!(run["reason"], "executables are not allowed");
    assert_eq!(run["fuel"], 0);
    assert_eq!(run["durationMs"], 0);
    assert!(run.get("bindingId").is_none() && run.get("fileId").is_none());
    let (status, _) = api.get(&format!("/v1/hooks/{UNKNOWN}/runs")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn bindings_are_created_listed_patched_and_deleted() {
    let api = api().await;
    let id = api.upload("scan").await;
    let filter = json!({"folderId": api.ops.id.to_string(), "mimeTypes": ["application/pdf"],
        "minSize": 1, "maxSize": 100});
    let (status, binding) = api
        .bind(
            json!({"componentId": id, "trigger": "pre_commit", "filter": filter,
            "priority": 3, "failOpen": true}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{binding}");
    assert_eq!(binding["filter"], filter);
    assert_eq!(binding["enabled"], false, "bindings start disabled");
    assert_eq!(binding["failOpen"], true);
    let (_, component) = api.get(&format!("/v1/hooks/{id}")).await;
    assert_eq!(component["state"], "bound");

    let unreadable = json!({"componentId": id, "trigger": "post_commit",
        "filter": {"folderId": api.unreadable.id.to_string()}});
    let (status, body) = api.bind(unreadable).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let unknown = json!({"componentId": UNKNOWN, "trigger": "post_commit"});
    assert_eq!(api.bind(unknown).await.0, StatusCode::NOT_FOUND);

    let (status, list) = api.get("/v1/hook-bindings").await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["bindings"].as_array().unwrap().len(), 1);
    let binding_id = binding["id"].as_str().unwrap();
    let (status, enabled) = api.patch(binding_id, json!({"enabled": true})).await;
    assert_eq!(
        (status, &enabled["enabled"]),
        (StatusCode::OK, &json!(true))
    );
    assert_eq!(enabled["priority"], 3, "absent fields stay");

    let path = format!("/v1/hook-bindings/{binding_id}");
    let (status, _) = api
        .send(Method::DELETE, &path, Some(ADMIN), Payload::None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = api
        .send(Method::DELETE, &path, Some(ADMIN), Payload::None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = api.patch(binding_id, json!({"enabled": false})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn rebinding_version_three_to_two_makes_later_uploads_run_two() {
    let world = FakeWorld::new();
    let recorder = Arc::new(Recorder::default());
    let mut services = world.services.clone();
    services.hooks = recorder.clone();
    let api = api_with(world, services).await;
    let _v1 = api.upload("scan").await;
    let v2 = api.upload("scan").await;
    let v3 = api.upload("scan").await;
    let other = api.upload("other").await;
    let (_, binding) = api
        .bind(json!({"componentId": v3, "trigger": "pre_commit", "enabled": true}))
        .await;
    let binding = binding["id"].as_str().unwrap();
    assert_eq!(api.upload_file("a.txt").await, StatusCode::CREATED);

    let (status, rebound) = api.patch(binding, json!({"componentId": v2})).await;
    assert_eq!(status, StatusCode::OK, "{rebound}");
    assert_eq!(rebound["componentId"], v2.as_str());
    assert_eq!(api.upload_file("b.txt").await, StatusCode::CREATED);
    let ran: Vec<String> = recorder
        .0
        .lock()
        .unwrap()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(ran, [v3, v2.clone()]);

    let (status, body) = api.patch(binding, json!({"componentId": other})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_component");
    let (_, list) = api.get("/v1/hook-bindings").await;
    assert_eq!(list["bindings"][0]["componentId"], v2.as_str(), "unchanged");
}

#[tokio::test]
async fn upload_bind_enable_disable_and_rebind_each_write_an_audit_entry() {
    let api = api().await;
    let v1 = api.upload("scan").await;
    let v2 = api.upload("scan").await;
    let (_, binding) = api
        .bind(json!({"componentId": v1, "trigger": "pre_commit"}))
        .await;
    let binding = binding["id"].as_str().unwrap();
    api.patch(binding, json!({"enabled": true})).await;
    api.patch(binding, json!({"enabled": false})).await;
    api.patch(binding, json!({"componentId": v2})).await;

    let uploaded = api.world.uow.events_of(EventKind::HookUploaded).await;
    let created = api.world.uow.events_of(EventKind::HookBindingCreated).await;
    let updated = api.world.uow.events_of(EventKind::HookBindingUpdated).await;
    assert_eq!((uploaded.len(), created.len(), updated.len()), (2, 1, 3));
    for event in uploaded.iter().chain(&created).chain(&updated) {
        assert!(event.audited, "{:?} is audited", event.kind);
        assert_eq!(event.actor.as_ref().unwrap().as_str(), "root");
    }
    assert_eq!(created[0].payload["binding"], binding);
    assert_eq!(created[0].payload["component"], v1.as_str());
    assert_eq!(created[0].payload["version"], 1);
    let enable = &updated[0];
    assert_eq!(
        enable.payload["changes"]["enabled"],
        json!({"old": false, "new": true})
    );
    assert_eq!(enable.payload["binding"], binding);
    assert_eq!(enable.payload["version"], 1);
    assert_eq!(updated[1].payload["changes"]["enabled"]["new"], false);
    let rebind = &updated[2].payload;
    assert_eq!(
        rebind["changes"]["componentId"],
        json!({"old": v1, "new": v2})
    );
    assert_eq!(rebind["version"], 2);
}

/// A caller of another tenant's admin cannot reach this tenant's components or bindings.
#[tokio::test]
async fn another_tenants_admin_sees_nothing() {
    let api = api().await;
    let id = api.upload("scan").await;
    let other = RequestContext {
        tenant: api.world.other_tenant(),
        ..api.world.admin_ctx("mallory")
    };
    let s = &api.world.services;
    let get = rustdrive_application::usecases::hooks::components::get_component(
        s,
        &other,
        HookComponentId::from_uuid(id.parse().unwrap()),
    )
    .await;
    assert_eq!(
        get.unwrap_err().code(),
        rustdrive_application::ErrorCode::NotFound
    );
}
