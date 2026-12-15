//! `GET /v1/usage`, the tenant admin's `/v1/admin/usage*` and the 507 `quota_exceeded`
//! problem of every byte-adding REST operation (quotas tasks 4.1, 4.2), against the fakes.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::ports::Clock as _;
use rustdrive_application::quota::PLAN_SYNC_TENANT_KIND;
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::usecases::upload::target_from;
use rustdrive_application::usecases::upload::testing::{provision_keys, upload_bytes, upload_to};
use rustdrive_domain::{DriveRole, EventKind, Node, Scope, SubjectId, Version};
use rustdrive_http::{ApiState, AppState, PageTokens, router_with_page_tokens};
use serde_json::{Value, json};
use tower::ServiceExt;

const ADMIN: &str = "admin-token";
/// Admin scope, but not `drive.admin.quotas`.
const SCOPED_MEMBER: &str = "scoped-member-token";
/// `drive.admin.quotas` and the admin scope, without `rustdrive:write`.
const READ_ONLY_ADMIN: &str = "read-only-admin-token";
const ALICE: &str = "alice-token";
const BOB: &str = "bob-token";

/// A shared drive organized by alice with bob as a member: alice stored `a.txt` in two
/// 10-byte versions, bob a 4-byte `b.txt`.
struct Env {
    world: FakeWorld,
    root: Node,
    file: Node,
    first: Version,
}

async fn env() -> Env {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    let (drive, root) = world.shared_drive("Team", "alice").await;
    world.add_member(drive.id, "bob", DriveRole::Member).await;
    for who in ["alice", "bob", "root"] {
        world.join(who).await;
    }
    let alice = world.ctx("alice");
    let up = upload_bytes(&world, &alice, root.id, "a.txt", b"0123456789").await;
    let target = target_from(None, None, Some(up.node.id)).unwrap();
    upload_to(&world, &alice, target, b"abcdefghij").await;
    upload_bytes(&world, &world.ctx("bob"), root.id, "b.txt", b"bbbb").await;
    Env {
        world,
        root,
        file: up.node,
        first: up.version,
    }
}

impl Env {
    fn app(&self) -> axum::Router {
        let world = &self.world;
        let auth = FakeAuthenticator::default();
        auth.insert(ADMIN, world.admin_ctx("root"));
        let mut scoped = world.ctx("carol");
        scoped.scopes = BTreeSet::from([Scope::Read, Scope::Write, Scope::Admin]);
        auth.insert(SCOPED_MEMBER, scoped);
        let mut read_only = world.admin_ctx("root");
        read_only.scopes = BTreeSet::from([Scope::Read, Scope::Admin]);
        auth.insert(READ_ONLY_ADMIN, read_only);
        auth.insert(ALICE, world.ctx("alice"));
        auth.insert(BOB, world.ctx("bob"));
        let health = ApiState {
            probes: Vec::new(),
            draining: Arc::new(AtomicBool::new(false)),
            probe_timeout: Duration::from_secs(1),
        };
        let state = AppState {
            auth: Arc::new(auth),
            router: Arc::new(TenantRouter::single(world.services.clone())),
        };
        router_with_page_tokens(health, state, PageTokens::new(b"usage-test-key"))
    }

    async fn send(&self, req: Request<Body>) -> (StatusCode, Value) {
        let res = self.app().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn call(&self, method: Method, path: &str, token: &str) -> (StatusCode, Value) {
        self.send(
            request(method, path, Some(token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
    }

    /// Enforces `limit` bytes on the tenant.
    async fn limit(&self, limit: u64) {
        let now = self.world.clock.now();
        let state = self.world.uow.shared_state();
        let mut state = state.lock().await;
        state
            .usage
            .limit_tenant(self.world.tenant(), Some(limit), now);
    }

    async fn plan_sync_jobs(&self) -> usize {
        let state = self.world.uow.state().await;
        let jobs = state.jobs.jobs.values();
        jobs.filter(|j| j.kind == PLAN_SYNC_TENANT_KIND).count()
    }
}

fn request(method: Method, path: &str, token: Option<&str>) -> axum::http::request::Builder {
    let builder = Request::builder().method(method).uri(path);
    match token {
        Some(token) => builder.header("authorization", format!("Bearer {token}")),
        None => builder,
    }
}

fn json_request(method: Method, path: &str, token: &str, body: &Value) -> Request<Body> {
    request(method, path, Some(token))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

#[tokio::test]
async fn a_member_reads_the_tenant_figure_and_only_their_own() {
    let env = env().await;
    env.limit(100).await;
    let (status, body) = env.call(Method::GET, "/v1/usage", BOB).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({
            "tenant": {"usedBytes": 24, "pendingBytes": 0, "limitBytes": 100, "level": 0,
                       "plan": null},
            "caller": {"usedBytes": 4, "pendingBytes": 0, "capBytes": null, "level": 0},
            "enforced": true,
        }),
        "no physical bytes, no other user's figure"
    );
    let text = body.to_string();
    assert!(
        !text.contains("alice") && !text.contains("physical"),
        "{text}"
    );
    let (status, _) = env.call(Method::GET, "/v1/admin/usage", BOB).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn without_a_token_every_usage_route_is_401() {
    let env = env().await;
    for (method, path) in [
        (Method::GET, "/v1/usage"),
        (Method::GET, "/v1/admin/usage"),
        (Method::GET, "/v1/admin/usage/users"),
        (Method::PUT, "/v1/admin/usage/users/bob/cap"),
        (Method::DELETE, "/v1/admin/usage/users/bob/cap"),
        (Method::POST, "/v1/admin/usage/refresh-plan"),
        (Method::GET, "/v1/admin/usage/snapshots"),
    ] {
        let req = request(method.clone(), path, None).body(Body::empty());
        let (status, body) = env.send(req.unwrap()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}: {body}");
    }
}

#[tokio::test]
async fn admin_routes_need_the_permission_and_the_scopes() {
    let env = env().await;
    let cap = json!({"capBytes": 5});
    let calls = [
        (Method::GET, "/v1/admin/usage", None),
        (Method::GET, "/v1/admin/usage/users", None),
        (Method::PUT, "/v1/admin/usage/users/bob/cap", Some(&cap)),
        (Method::DELETE, "/v1/admin/usage/users/bob/cap", None),
        (Method::POST, "/v1/admin/usage/refresh-plan", None),
        (Method::GET, "/v1/admin/usage/snapshots", None),
    ];
    for (method, path, body) in &calls {
        let send = |token: &'static str| {
            let req = match body {
                Some(body) => json_request(method.clone(), path, token, body),
                None => request(method.clone(), path, Some(token))
                    .body(Body::empty())
                    .unwrap(),
            };
            env.send(req)
        };
        let (status, problem) = send(SCOPED_MEMBER).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {problem}");
        assert_eq!(problem["code"], "forbidden", "{path}");
        let (status, problem) = send(ALICE).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {problem}");
        assert_eq!(problem["code"], "insufficient_scope", "{path}");
    }
    // A cap also needs the write scope.
    let req = json_request(
        Method::PUT,
        "/v1/admin/usage/users/bob/cap",
        READ_ONLY_ADMIN,
        &cap,
    );
    let (status, problem) = env.send(req).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{problem}");
    assert_eq!(problem["code"], "insufficient_scope");
    assert!(env.world.uow.events_of(EventKind::AuthzDenied).await.len() >= 6);
    assert_eq!(
        env.world.uow.events_of(EventKind::QuotaCapSet).await.len(),
        0
    );
    assert_eq!(env.plan_sync_jobs().await, 0);
}

#[tokio::test]
async fn the_admin_view_carries_the_plans_state() {
    let env = env().await;
    env.limit(100).await;
    let (status, body) = env.call(Method::GET, "/v1/admin/usage", ADMIN).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["tenant"]["usedBytes"], 24);
    assert_eq!(body["tenant"]["limitBytes"], 100);
    assert_eq!(body["planStatus"], "fallback");
    assert_eq!(body["enforced"], true);
    assert!(body["reconciledAt"].is_string(), "{body}");
    assert_eq!(body["syncError"], Value::Null);
    assert_eq!(body["overrideBytes"], Value::Null);
}

#[tokio::test]
async fn users_page_with_signed_tokens_and_caps_round_trip() {
    let env = env().await;
    // Reconciled, so the cap is enforced and has a level.
    env.limit(1000).await;
    let (status, body) = env
        .call(Method::GET, "/v1/admin/usage/users?pageSize=1", ADMIN)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["users"][0]["subject"], "alice");
    assert_eq!(body["users"][0]["usedBytes"], 20);
    let token = body["nextPageToken"].as_str().unwrap().to_owned();
    let path = format!("/v1/admin/usage/users?pageSize=1&pageToken={token}");
    let (_, second) = env.call(Method::GET, &path, ADMIN).await;
    assert_eq!(second["users"][0]["subject"], "bob");
    assert!(second.get("nextPageToken").is_none(), "{second}");
    // The token is bound to its sort.
    let path = format!("/v1/admin/usage/users?sort=cap&pageSize=1&pageToken={token}");
    let (status, _) = env.call(Method::GET, &path, ADMIN).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let cap = json!({"capBytes": 3});
    let req = json_request(Method::PUT, "/v1/admin/usage/users/bob/cap", ADMIN, &cap);
    let (status, body) = env.send(req).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"subject": "bob", "usedBytes": 4, "pendingBytes": 0, "capBytes": 3,
               "level": 100})
    );
    let (_, by_cap) = env
        .call(Method::GET, "/v1/admin/usage/users?sort=cap", ADMIN)
        .await;
    assert_eq!(by_cap["users"][0]["subject"], "bob");
    let (status, _) = env
        .call(Method::DELETE, "/v1/admin/usage/users/bob/cap", ADMIN)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, bob) = env.call(Method::GET, "/v1/usage", BOB).await;
    assert_eq!(bob["caller"]["capBytes"], Value::Null);
    assert_eq!(
        env.world.uow.events_of(EventKind::QuotaCapSet).await.len(),
        2
    );
}

#[tokio::test]
async fn a_cap_for_someone_outside_the_tenant_is_422_and_stores_nothing() {
    let env = env().await;
    let cap = json!({"capBytes": 3});
    let path = "/v1/admin/usage/users/mallory/cap";
    let (status, body) = env.send(json_request(Method::PUT, path, ADMIN, &cap)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_subject");
    let state = env.world.uow.state().await;
    let key = (env.world.tenant(), SubjectId::new("mallory"));
    assert!(!state.usage.users.contains_key(&key));
}

#[tokio::test]
async fn a_refresh_is_accepted_and_queues_one_sync() {
    let env = env().await;
    for _ in 0..2 {
        let (status, body) = env
            .call(Method::POST, "/v1/admin/usage/refresh-plan", ADMIN)
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    }
    assert_eq!(env.plan_sync_jobs().await, 1);
}

#[tokio::test]
async fn snapshots_are_listed_without_physical_bytes_and_bad_ranges_are_400() {
    let env = env().await;
    let day = env.world.clock.now().date() - time::Duration::days(1);
    {
        let state = env.world.uow.shared_state();
        let mut state = state.lock().await;
        let row = rustdrive_application::ports::DailyUsage {
            day,
            logical: 24,
            peak: 30,
            reserved: 0,
            physical: 14,
            versions: 3,
            plan: None,
            limit: Some(100),
            taken_at: env.world.clock.now(),
        };
        state
            .usage_reports
            .snapshots
            .insert((env.world.tenant(), day), row);
    }
    let (status, body) = env
        .call(Method::GET, "/v1/admin/usage/snapshots", ADMIN)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let row = &body["snapshots"][0];
    assert_eq!(row["usedBytes"], 24);
    assert_eq!(row["peakBytes"], 30);
    assert_eq!(row["limitBytes"], 100);
    assert!(row.get("physicalBytes").is_none(), "{row}");
    assert!(row["day"].as_str().unwrap().len() == 10, "{row}");
    for query in [
        "from=yesterday",
        "from=2026-12-10&to=2026-12-01",
        "from=2025-01-01&to=2026-12-01",
    ] {
        let path = format!("/v1/admin/usage/snapshots?{query}");
        let (status, body) = env.call(Method::GET, &path, ADMIN).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {body}");
    }
}

// --- 4.2: the 507 of every byte-adding operation ------------------------------------------

/// Asserts a 507 `quota_exceeded` problem with these figures.
fn assert_refused(status: StatusCode, body: &Value, scope: &str, figures: (u64, u64, u64)) {
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE, "{body}");
    assert_eq!(body["code"], "quota_exceeded", "{body}");
    assert_eq!(body["scope"], scope, "{body}");
    let (limit, used, required) = figures;
    assert_eq!(
        (
            &body["limitBytes"],
            &body["usedBytes"],
            &body["requiredBytes"]
        ),
        (&json!(limit), &json!(used), &json!(required)),
        "{body}"
    );
}

fn simple_upload(path: &str, content: &'static [u8]) -> Request<Body> {
    request(Method::POST, path, Some(ALICE))
        .header("content-type", "text/plain")
        .body(Body::from(content))
        .unwrap()
}

#[tokio::test]
async fn every_byte_adding_operation_past_the_limit_is_507_with_its_figures() {
    let env = env().await;
    env.limit(25).await;
    let (root, file) = (env.root.id, env.file.id);
    let upload = format!("/v1/files?uploadType=media&parentId={root}&name=c.txt");
    let (status, body) = env.send(simple_upload(&upload, b"123456")).await;
    assert_refused(status, &body, "tenant", (25, 24, 6));

    let version = format!("/v1/files?uploadType=media&fileId={file}");
    let (status, body) = env.send(simple_upload(&version, b"123456")).await;
    assert_refused(status, &body, "tenant", (25, 24, 6));

    let metadata = format!(
        "parentId {},name {}",
        STANDARD.encode(root.to_string()),
        STANDARD.encode("big.bin")
    );
    let tus = request(Method::POST, "/v1/uploads", Some(ALICE))
        .header("tus-resumable", "1.0.0")
        .header("upload-length", "6")
        .header("upload-metadata", metadata)
        .body(Body::empty())
        .unwrap();
    let (status, body) = env.send(tus).await;
    assert_refused(status, &body, "tenant", (25, 24, 6));

    let copy = json!({"parentId": root.to_string(), "name": "copy.txt"});
    let path = format!("/v1/files/{file}/copy");
    let (status, body) = env
        .send(json_request(Method::POST, &path, ALICE, &copy))
        .await;
    assert_refused(status, &body, "tenant", (25, 24, 10));

    let path = format!("/v1/files/{file}/versions/{}/restore", env.first.id);
    let (status, body) = env.call(Method::POST, &path, ALICE).await;
    assert_refused(status, &body, "tenant", (25, 24, 10));

    // Nothing was stored, and reading still works.
    let (_, usage) = env.call(Method::GET, "/v1/usage", ALICE).await;
    assert_eq!(usage["tenant"]["usedBytes"], 24);
    assert_eq!(usage["tenant"]["pendingBytes"], 0);
    let path = format!("/v1/files/{file}/content");
    let (status, _) = env.call(Method::GET, &path, ALICE).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_users_cap_refusal_names_the_user_scope() {
    let env = env().await;
    env.limit(1000).await;
    let cap = json!({"capBytes": 22});
    let req = json_request(Method::PUT, "/v1/admin/usage/users/alice/cap", ADMIN, &cap);
    assert_eq!(env.send(req).await.0, StatusCode::OK);
    let root = env.root.id;
    let upload = format!("/v1/files?uploadType=media&parentId={root}&name=c.txt");
    let (status, body) = env.send(simple_upload(&upload, b"123")).await;
    assert_refused(status, &body, "user", (22, 20, 3));
    assert!(
        body["detail"].as_str().unwrap().contains("cap"),
        "the detail names the scope: {body}"
    );
}
