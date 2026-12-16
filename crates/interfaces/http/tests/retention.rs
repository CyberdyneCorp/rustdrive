//! Retention policies (`/v1/admin/retention/policies*`), legal holds (`/v1/admin/legal-holds*`)
//! and the 409 `retained` of the deletions they stop (retention R3, R6 to R9, R20), against the
//! fakes.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld, test_tenant};
use rustdrive_application::ports::Clock as _;
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::usecases::upload::target_from;
use rustdrive_application::usecases::upload::testing::{provision_keys, upload_bytes, upload_to};
use rustdrive_domain::{EventKind, Node, Permission, Scope, TenantId, Version};
use rustdrive_http::{ApiState, AppState, PageTokens, router_with_page_tokens};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

/// Every admin permission, `drive.admin.legal_hold` included.
const COUNSEL: &str = "counsel-token";
/// What the admin role implies: policies, no holds.
const ADMIN: &str = "admin-token";
/// `drive.admin.retention` and the admin scope, without `rustdrive:write`.
const READ_ONLY_ADMIN: &str = "read-only-admin-token";
const ALICE: &str = "alice-token";
/// An administrator of another tenant with every permission.
const OTHER_TENANT: &str = "other-tenant-token";

const POLICIES: &str = "/v1/admin/retention/policies";
const TENANT_POLICY: &str = "/v1/admin/retention/policies/tenant";
const PREVIEW: &str = "/v1/admin/retention/policies/preview";
const HOLDS: &str = "/v1/admin/legal-holds";
const REFUSAL: &str = "this content is kept by your organization's retention rules";

/// Alice's personal drive with `a.txt` in two versions.
struct Env {
    world: FakeWorld,
    app: axum::Router,
    root: Node,
    file: Node,
    first: Version,
}

async fn env() -> Env {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    world.join("alice").await;
    let (_, root) = world.personal_drive("alice").await;
    let alice = world.ctx("alice");
    let up = upload_bytes(&world, &alice, root.id, "a.txt", b"0123456789").await;
    let target = target_from(None, None, Some(up.node.id)).unwrap();
    upload_to(&world, &alice, target, b"abcdefghij").await;
    let app = app(&world).await;
    Env {
        world,
        app,
        root,
        file: up.node,
        first: up.version,
    }
}

async fn app(world: &FakeWorld) -> axum::Router {
    let auth = FakeAuthenticator::default();
    auth.insert(COUNSEL, world.admin_ctx("counsel"));
    let mut admin = world.admin_ctx("root");
    admin.permissions = permissions_for(&admin.roles);
    assert!(!admin.permissions.contains(&Permission::AdminLegalHold));
    let mut read_only = admin.clone();
    read_only.scopes = BTreeSet::from([Scope::Read, Scope::Admin]);
    auth.insert(ADMIN, admin);
    auth.insert(READ_ONLY_ADMIN, read_only);
    auth.insert(ALICE, world.ctx("alice"));
    let mut other = world.admin_ctx("eve");
    other.tenant = TenantId::from_uuid(Uuid::from_u128(0xB));
    let mut row = test_tenant(other.tenant, world.clock.now());
    row.short_id = "t1".into();
    let state = world.uow.shared_state();
    state.lock().await.tenants.tenants.insert(other.tenant, row);
    auth.insert(OTHER_TENANT, other);
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services.clone())),
    };
    router_with_page_tokens(health, state, PageTokens::new(b"retention-test-key"))
}

impl Env {
    async fn call(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {token}"));
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
        let res = self.app.clone().oneshot(req.body(body).unwrap()).await;
        let res = res.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, body)
    }

    async fn get(&self, path: &str, token: &str) -> (StatusCode, Value) {
        self.call(Method::GET, path, token, None).await
    }

    async fn post(&self, path: &str, token: &str, body: Value) -> (StatusCode, Value) {
        self.call(Method::POST, path, token, Some(body)).await
    }

    async fn put(&self, path: &str, token: &str, body: Value) -> (StatusCode, Value) {
        self.call(Method::PUT, path, token, Some(body)).await
    }

    async fn delete(&self, path: &str, token: &str) -> (StatusCode, Value) {
        self.call(Method::DELETE, path, token, None).await
    }

    /// Places a hold on the file and returns its ID.
    async fn hold(&self, name: &str) -> String {
        let (status, body) = self.post(HOLDS, COUNSEL, self.case(name)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["hold"]["id"].as_str().unwrap().to_owned()
    }

    fn case(&self, name: &str) -> Value {
        let targets = json!([{"nodeId": self.file.id.as_uuid()}]);
        json!({"name": name, "reason": "litigation", "targets": targets})
    }

    /// Every route of this area with a body it accepts.
    fn routes(&self, hold: &str) -> Vec<(Method, String, Option<Value>)> {
        let mut routes = Self::policy_routes("tenant");
        routes.extend(self.hold_routes(hold));
        routes
    }

    fn policy_routes(scope: &str) -> Vec<(Method, String, Option<Value>)> {
        let rules = json!({"trashDays": "forever"});
        let policy = format!("{POLICIES}/{scope}");
        vec![
            (Method::GET, POLICIES.into(), None),
            (Method::GET, policy.clone(), None),
            (
                Method::POST,
                PREVIEW.into(),
                Some(json!({"scope": scope, "rules": rules})),
            ),
            (Method::PUT, policy.clone(), Some(json!({"rules": rules}))),
            (Method::DELETE, format!("{policy}/pending"), None),
        ]
    }

    fn hold_routes(&self, hold: &str) -> Vec<(Method, String, Option<Value>)> {
        let targets = json!({"targets": [{"nodeId": self.root.id.as_uuid()}]});
        let release = json!({"reason": "settled", "confirmName": "Case 7"});
        vec![
            (Method::GET, HOLDS.into(), None),
            (Method::POST, HOLDS.into(), Some(self.case("Case 8"))),
            (Method::GET, format!("{HOLDS}/{hold}"), None),
            (Method::GET, format!("{HOLDS}/{hold}/targets"), None),
            (
                Method::POST,
                format!("{HOLDS}/{hold}/targets"),
                Some(targets),
            ),
            (
                Method::POST,
                format!("{HOLDS}/{hold}/release"),
                Some(release),
            ),
        ]
    }
}

fn code(body: &Value) -> &str {
    body["code"].as_str().unwrap_or_default()
}

// --- Who may call ---

#[tokio::test]
async fn every_route_needs_a_token_the_admin_scope_and_its_permission() {
    let env = env().await;
    let hold = env.hold("Case 7").await;
    for (method, path, body) in env.routes(&hold) {
        let label = format!("{method} {path}");
        let (status, _) = env
            .call(method.clone(), &path, "forged", body.clone())
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{label}");
        let (status, answer) = env.call(method.clone(), &path, ALICE, body.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{label}");
        assert_eq!(code(&answer), "insufficient_scope", "{label}");
    }
    let before = env.world.uow.events_of(EventKind::AuthzDenied).await.len();
    let routes = env.hold_routes(&hold);
    for (method, path, body) in routes.clone() {
        let label = format!("{method} {path}");
        let (status, answer) = env.call(method, &path, ADMIN, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{label}");
        assert_eq!(code(&answer), "forbidden", "{label}");
        assert!(!answer.to_string().contains("Case 7"), "{label}: {answer}");
    }
    let denials = env.world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denials.len() - before, routes.len(), "each is recorded");
    for denial in &denials[before..] {
        assert_eq!(denial.payload["needed"], "drive.admin.legal_hold");
        assert!(denial.payload["operation"].is_string());
    }
    let (_, found) = env.get(&format!("{HOLDS}/{hold}"), COUNSEL).await;
    assert_eq!(found["release"], Value::Null);
    assert_eq!(found["targets"], 1);
}

#[tokio::test]
async fn another_tenants_folder_file_and_hold_are_404() {
    let env = env().await;
    let hold = env.hold("Case 7").await;
    let folder = env.root.id.to_string();
    let routes = Env::policy_routes(&folder).into_iter().skip(1);
    for (method, path, body) in routes.chain(env.hold_routes(&hold).into_iter().skip(1)) {
        let label = format!("{method} {path}");
        let (status, answer) = env.call(method, &path, OTHER_TENANT, body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{label}: {answer}");
        assert_eq!(code(&answer), "not_found", "{label}");
    }
    let (_, holds) = env.get(&format!("{HOLDS}?state=all"), OTHER_TENANT).await;
    assert_eq!(holds, json!({"holds": []}));
    let (_, policies) = env.get(POLICIES, ADMIN).await;
    assert_eq!(policies["policies"].as_array().unwrap().len(), 1);
    assert_eq!(policies["policies"][0]["inForce"], Value::Null);
}

// --- Policies ---

#[tokio::test]
async fn without_a_policy_the_installations_behavior_shows() {
    let env = env().await;
    let (status, body) = env.get(TENANT_POLICY, ADMIN).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({
            "scope": "tenant",
            "inForce": null,
            "pending": null,
            "effective": {
                "trashDays": {"value": 30, "source": "installation"},
                "versionKeepLast": null,
                "versionKeepDays": null,
            },
        })
    );
}

#[tokio::test]
async fn a_change_that_keeps_longer_applies_at_once_rule_by_rule() {
    let env = env().await;
    let rules = json!({"rules": {"trashDays": "forever"}});
    let folder = env.root.id.to_string();
    let path = format!("{POLICIES}/{folder}");
    let (status, body) = env.put(&path, ADMIN, rules).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["pending"], Value::Null);
    assert_eq!(body["inForce"]["revision"], 1);
    assert_eq!(body["inForce"]["createdBy"], "root");
    assert_eq!(body["inForce"]["rules"]["trashDays"], "forever");
    assert_eq!(
        body["effective"]["trashDays"],
        json!({"value": "forever", "source": folder})
    );
    let (_, list) = env.get(POLICIES, ADMIN).await;
    let scopes: Vec<_> = list["policies"].as_array().unwrap().iter().collect();
    assert_eq!(scopes.len(), 2);
    assert_eq!(scopes[0]["scope"], "tenant");
    assert_eq!(scopes[1], &body);
}

#[tokio::test]
async fn a_shortening_needs_its_preview_waits_and_can_be_cancelled() {
    let env = env().await;
    let rules = json!({"trashDays": 7, "versionKeepLast": 1});
    let (status, body) = env
        .put(TENANT_POLICY, ADMIN, json!({ "rules": rules }))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(code(&body), "confirmation_invalid");

    let request = json!({"scope": "tenant", "rules": rules});
    let (status, preview) = env.post(PREVIEW, ADMIN, request).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["shortens"], true);
    assert_eq!(
        preview["due"],
        json!({"trashedItems": 0, "trashedBytes": 0, "versions": 1, "versionBytes": 10})
    );
    assert!(preview["expiresAt"].is_string());
    let token = preview["confirmationToken"].as_str().unwrap();

    let other = json!({"rules": {"trashDays": 6}, "confirmationToken": token});
    let (status, body) = env.put(TENANT_POLICY, ADMIN, other).await;
    assert_eq!(
        (status, code(&body)),
        (StatusCode::CONFLICT, "confirmation_invalid")
    );

    let confirmed = json!({"rules": rules, "confirmationToken": token});
    let (status, body) = env.put(TENANT_POLICY, ADMIN, confirmed).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["inForce"], Value::Null);
    assert_eq!(body["pending"]["rules"]["trashDays"], 7);
    assert_eq!(body["pending"]["effectiveAt"], preview["effectiveAt"]);
    assert_eq!(body["effective"]["trashDays"]["value"], 30, "not yet");

    let pending = format!("{TENANT_POLICY}/pending");
    let (status, cancelled) = env.delete(&pending, ADMIN).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cancelled, body["pending"]);
    let (status, _) = env.delete(&pending, ADMIN).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_preview_of_a_longer_period_has_no_token() {
    let env = env().await;
    let request = json!({"scope": "tenant", "rules": {"trashDays": 90}});
    let (status, body) = env.post(PREVIEW, READ_ONLY_ADMIN, request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["shortens"], false);
    assert!(body.get("confirmationToken").is_none());
    assert!(body.get("expiresAt").is_none());
}

#[tokio::test]
async fn a_change_needs_the_write_scope_and_rules_within_their_bounds() {
    let env = env().await;
    let longer = json!({"rules": {"trashDays": 90}});
    for (method, path, body) in [
        (Method::PUT, TENANT_POLICY.to_owned(), Some(longer.clone())),
        (Method::DELETE, format!("{TENANT_POLICY}/pending"), None),
    ] {
        let (status, answer) = env.call(method, &path, READ_ONLY_ADMIN, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(code(&answer), "insufficient_scope");
    }
    let file = format!("{POLICIES}/{}", env.file.id);
    for (path, body) in [
        (TENANT_POLICY, json!({"rules": {"trashDays": 0}})),
        (TENANT_POLICY, json!({"rules": {"trashDays": 3651}})),
        (TENANT_POLICY, json!({"rules": {"trashDays": "never"}})),
        (TENANT_POLICY, json!({"rules": {"versionKeepLast": 0}})),
        (TENANT_POLICY, json!({"rules": {"trashdays": 90}})),
        ("/v1/admin/retention/policies/drive", longer.clone()),
        (&file, longer),
    ] {
        let (status, answer) = env.put(path, ADMIN, body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path} {body}: {answer}");
        assert_eq!(code(&answer), "invalid_request");
    }
    let changes = env
        .world
        .uow
        .events_of(EventKind::RetentionPolicyChanged)
        .await;
    assert_eq!(changes.len(), 0);
}

// --- Holds ---

#[tokio::test]
async fn a_hold_is_placed_extended_listed_and_lifted() {
    let env = env().await;
    let (status, placed) = env.post(HOLDS, COUNSEL, env.case("Case 7")).await;
    assert_eq!(status, StatusCode::CREATED, "{placed}");
    let file = json!({"kind": "file", "nodeId": env.file.id.as_uuid()});
    assert_eq!(placed["added"], json!([file]));
    assert_eq!(placed["partlyDeleted"], json!([]));
    let hold = &placed["hold"];
    assert_eq!(hold["name"], "Case 7");
    assert_eq!(hold["reason"], "litigation");
    assert_eq!(hold["placedBy"], "counsel");
    assert_eq!(hold["release"], Value::Null);
    assert_eq!(
        (&hold["targets"], &hold["derivedTargets"]),
        (&json!(1), &json!(0))
    );
    let path = format!("{HOLDS}/{}", hold["id"].as_str().unwrap());

    let more = json!({"targets": [
        {"nodeId": env.file.id.as_uuid()},
        {"driveId": env.root.drive.as_uuid()},
        {"user": "alice"},
    ]});
    let (status, added) = env.post(&format!("{path}/targets"), COUNSEL, more).await;
    assert_eq!(status, StatusCode::OK, "{added}");
    let drive = json!({"kind": "drive", "nodeId": env.root.id.as_uuid()});
    let alice = json!({"kind": "user", "user": "alice"});
    let mut kinds = added["added"].as_array().unwrap().clone();
    kinds.sort_by_key(ToString::to_string);
    assert_eq!(kinds, [drive, alice], "the file was held already");
    assert_eq!(added["hold"]["targets"], 3);

    let (_, page) = env
        .get(&format!("{path}/targets?pageSize=2"), COUNSEL)
        .await;
    assert_eq!(page["targets"].as_array().unwrap().len(), 2);
    assert_eq!(page["targets"][0]["target"], file);
    assert_eq!(page["targets"][0]["derived"], false);
    assert_eq!(page["targets"][0]["addedBy"], "counsel");
    let token = page["nextPageToken"].as_str().unwrap();
    let next = format!("{path}/targets?pageSize=2&pageToken={token}");
    let (_, rest) = env.get(&next, COUNSEL).await;
    assert_eq!(rest["targets"].as_array().unwrap().len(), 1);
    assert!(rest.get("nextPageToken").is_none());

    let release = format!("{path}/release");
    for wrong in [
        json!({"reason": "settled", "confirmName": "Case 8"}),
        json!({"reason": " ", "confirmName": "Case 7"}),
        json!({"reason": "settled"}),
    ] {
        let (status, body) = env.post(&release, COUNSEL, wrong.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{wrong}: {body}");
    }
    let settled = json!({"reason": "settled", "confirmName": "Case 7"});
    let (status, lifted) = env.post(&release, COUNSEL, settled.clone()).await;
    assert_eq!(status, StatusCode::OK, "{lifted}");
    assert_eq!(lifted["release"]["by"], "counsel");
    assert_eq!(lifted["release"]["reason"], "settled");
    assert_eq!(lifted["targets"], 3);
    assert_eq!(env.get(&path, COUNSEL).await, (StatusCode::OK, lifted));
    let (status, body) = env.post(&release, COUNSEL, settled).await;
    assert_eq!((status, code(&body)), (StatusCode::CONFLICT, "conflict"));
}

#[tokio::test]
async fn lifted_holds_are_listed_only_when_asked_for() {
    let env = env().await;
    let first = env.hold("Case 1").await;
    env.world.clock.advance(Duration::from_secs(1));
    let second = env.hold("Case 2").await;
    let release = json!({"reason": "settled", "confirmName": "Case 1"});
    env.post(&format!("{HOLDS}/{first}/release"), COUNSEL, release)
        .await;
    for (query, expected) in [
        ("", vec![&second]),
        ("?state=active", vec![&second]),
        ("?state=all", vec![&second, &first]),
    ] {
        let (status, body) = env.get(&format!("{HOLDS}{query}"), COUNSEL).await;
        assert_eq!(status, StatusCode::OK);
        let ids: Vec<_> = body["holds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, expected, "{query}");
    }
    let (_, page) = env
        .get(&format!("{HOLDS}?state=all&pageSize=1"), COUNSEL)
        .await;
    let token = page["nextPageToken"].as_str().unwrap();
    // A page token belongs to its query: the filter cannot change under it.
    let (status, _) = env
        .get(&format!("{HOLDS}?pageSize=1&pageToken={token}"), COUNSEL)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_hold_needs_targets_the_tenant_has() {
    let env = env().await;
    let id = Uuid::from_u128(0xBEEF);
    let place = |targets: Value| json!({"name": "Case", "reason": "suit", "targets": targets});
    for (targets, status, expected) in [
        (json!([]), 400, "invalid_request"),
        (
            json!([{"nodeId": id, "driveId": id}]),
            400,
            "invalid_request",
        ),
        (json!([{"folderId": id}]), 400, "invalid_request"),
        (json!([{"nodeId": id}]), 404, "not_found"),
        (json!([{"driveId": id}]), 404, "not_found"),
        (json!([{"user": "nobody"}]), 422, "invalid_subject"),
    ] {
        let (got, body) = env.post(HOLDS, COUNSEL, place(targets.clone())).await;
        assert_eq!((got.as_u16(), code(&body)), (status, expected), "{targets}");
    }
    let (_, holds) = env.get(&format!("{HOLDS}?state=all"), COUNSEL).await;
    assert_eq!(holds["holds"], json!([]), "nothing was placed");
}

// --- Refusals ---

#[tokio::test]
async fn deleting_held_content_is_409_retained_and_names_no_hold() {
    let env = env().await;
    env.hold("Case 7").await;
    let file = format!("/v1/files/{}", env.file.id);
    let version = format!("{file}/versions/{}", env.first.id);
    let shred = json!({"target": "blob", "versionId": env.first.id.as_uuid()});
    for (method, path, token, body) in [
        (Method::DELETE, file.as_str(), ALICE, None),
        (Method::DELETE, version.as_str(), ALICE, None),
        (Method::POST, "/v1/admin/keys/shred", ADMIN, Some(shred)),
    ] {
        let (status, body) = env.call(method, path, token, body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{path}: {body}");
        assert_eq!(code(&body), "retained", "{path}");
        assert_eq!(body["detail"], REFUSAL, "{path}");
    }
    let (status, _) = env.get(&version, ALICE).await;
    assert_eq!(status, StatusCode::OK, "nothing was deleted");
}

#[tokio::test]
async fn emptying_the_trash_says_how_many_items_were_kept() {
    let env = env().await;
    env.hold("Case 7").await;
    let alice = env.world.ctx("alice");
    let free = upload_bytes(&env.world, &alice, env.root.id, "b.txt", b"b").await;
    for id in [env.file.id, free.node.id] {
        let (status, _) = env
            .call(Method::POST, &format!("/v1/files/{id}/trash"), ALICE, None)
            .await;
        assert_eq!(status, StatusCode::OK, "trashing is allowed");
    }
    let trash = format!("/v1/trash?driveId={}", env.root.drive);
    let (status, body) = env.delete(&trash, ALICE).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"deleted": 1, "kept": 1}));
}

// --- Confidentiality (R6) ---

impl Env {
    async fn cursor(&self) -> String {
        let (_, body) = self.get("/v1/changes/start-cursor", ALICE).await;
        body["cursor"].as_str().unwrap().to_owned()
    }

    /// Everything the file's owner reads about it and its drive.
    async fn owners_view(&self) -> Vec<Value> {
        let (file, drive, root) = (self.file.id, self.root.drive, self.root.id);
        let mut view = Vec::new();
        for path in [
            format!("/v1/files/{file}"),
            format!("/v1/files/{file}?fields=id,name,etag,labels,metadata"),
            format!("/v1/files/{file}/versions"),
            format!("/v1/files/{file}/versions/{}", self.first.id),
            format!("/v1/files/{file}/storage"),
            format!("/v1/files/{file}/permissions"),
            format!("/v1/files?parentId={root}"),
            "/v1/files?q=name%20%3D%20%22a.txt%22".into(),
            format!("/v1/drives/{drive}"),
            format!("/v1/trash?driveId={drive}"),
            "/v1/usage".into(),
            "/v1/me".into(),
        ] {
            let (status, body) = self.get(&path, ALICE).await;
            assert_eq!(status, StatusCode::OK, "{path}: {body}");
            view.push(body);
        }
        view
    }

    async fn release(&self, hold: &str) {
        let body = json!({"reason": "settled", "confirmName": "Case 7"});
        let path = format!("{HOLDS}/{hold}/release");
        let (status, _) = self.post(&path, COUNSEL, body).await;
        assert_eq!(status, StatusCode::OK);
    }
}

/// Placing, extending and lifting a hold changes nothing its subject can read, and neither
/// does being refused.
#[tokio::test]
async fn a_hold_shows_in_no_view_and_no_change_of_its_content() {
    let env = env().await;
    let before = env.owners_view().await;
    let cursor = env.cursor().await;

    let hold = env.hold("Case 7").await;
    assert_eq!(env.owners_view().await, before, "placed");
    let more = json!({"targets": [{"user": "alice"}, {"driveId": env.root.drive.as_uuid()}]});
    env.post(&format!("{HOLDS}/{hold}/targets"), COUNSEL, more)
        .await;
    let file = format!("/v1/files/{}", env.file.id);
    let (status, _) = env.delete(&file, ALICE).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(env.owners_view().await, before, "extended and refused");
    env.release(&hold).await;
    assert_eq!(env.owners_view().await, before, "lifted");

    // Not even for the person who may see holds: the feed is not where they are.
    for token in [ALICE, COUNSEL] {
        let path = format!("/v1/changes?cursor={cursor}");
        let (status, page) = env.get(&path, token).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert_eq!(page["changes"], json!([]));
    }
}

/// A move out of a held folder adds a target to the hold; the answer and the change say only
/// what any move says.
#[tokio::test]
async fn moving_out_of_a_held_folder_says_nothing_of_the_hold() {
    let env = env().await;
    let folder =
        |name: &str| json!({"kind": "folder", "parentId": env.root.id.as_uuid(), "name": name});
    let (_, source) = env.post("/v1/files", ALICE, folder("held")).await;
    let (_, free) = env.post("/v1/files", ALICE, folder("free")).await;
    let file = format!("/v1/files/{}", env.file.id);
    let mut answers = Vec::new();
    for name in ["Case 7", ""] {
        let into = json!({"parentId": source["id"]});
        env.call(Method::PATCH, &file, ALICE, Some(into)).await;
        let hold = if name.is_empty() {
            None
        } else {
            let body =
                json!({"name": name, "reason": "suit", "targets": [{"nodeId": source["id"]}]});
            let (status, placed) = env.post(HOLDS, COUNSEL, body).await;
            assert_eq!(status, StatusCode::CREATED);
            Some(placed["hold"]["id"].as_str().unwrap().to_owned())
        };
        let cursor = env.cursor().await;
        let out = json!({"parentId": free["id"]});
        let (status, mut moved) = env.call(Method::PATCH, &file, ALICE, Some(out)).await;
        assert_eq!(status, StatusCode::OK, "{moved}");
        let path = format!("/v1/changes?cursor={cursor}");
        let (_, page) = env.get(&path, ALICE).await;
        let mut changes = page["changes"].clone();
        for answer in [&mut moved, &mut changes[0]] {
            for changing in ["etag", "modifiedAt", "at", "seq", "id"] {
                answer.as_object_mut().unwrap().remove(changing);
            }
        }
        answers.push((moved, changes));
        if let Some(hold) = hold {
            let (_, placed) = env.get(&format!("{HOLDS}/{hold}"), COUNSEL).await;
            assert_eq!(placed["derivedTargets"], 1);
            env.release(&hold).await;
        }
    }
    assert_eq!(answers[0], answers[1], "held or not");
    assert_eq!(answers[0].1.as_array().unwrap().len(), 1);
}

/// A subscription cannot ask for the hidden kinds, so no webhook ever carries them.
#[tokio::test]
async fn hidden_kinds_cannot_be_subscribed_to() {
    let env = env().await;
    for kind in [
        "legal_hold.placed",
        "legal_hold.changed",
        "legal_hold.released",
        "retention.refused",
        "retention.policy_changed",
    ] {
        let webhook = json!({
            "targetUrl": "https://hooks.example.com/rd",
            "filter": {"kinds": [kind]},
        });
        let (status, body) = env.post("/v1/webhooks", COUNSEL, webhook).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{kind}: {body}");
    }
}
