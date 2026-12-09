//! The API over `RebacAuthz` (phase 2, decision B1): the graph decides, product permissions
//! still come from the token (task 3.5), a denied download is audited without content (3.6),
//! and an unreachable graph is 503 on every authorized route, never a denial or an allow.
//!
//! The graph mirrors the fake database ([`MirroredRebac`]): it holds the relationships the
//! outbox writes for each drive, membership and node. The whole phase-1 suite also runs this
//! way with `RUSTDRIVE_TEST_AUTHZ=rebac`.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::tenancy::TenantRouter;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld, MirroredRebac, TestAuthz};
use rustdrive_application::usecases::download::testing::seed_file;
use rustdrive_domain::{EventKind, Role};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const ALICE: &str = "alice-token";
const BOB: &str = "bob-token";
const MALLORY: &str = "mallory-token";
const GUEST: &str = "guest-token";

struct Api {
    world: FakeWorld,
    app: axum::Router,
}

struct Reply {
    status: StatusCode,
    content_type: String,
    bytes: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes).unwrap_or(Value::Null)
    }
}

fn api() -> Api {
    let world = FakeWorld::with_authz(TestAuthz::Rebac);
    let auth = FakeAuthenticator::default();
    auth.insert(ALICE, world.ctx("alice"));
    auth.insert(BOB, world.ctx("bob"));
    auth.insert(MALLORY, world.ctx("mallory"));
    let mut guest = world.ctx("gina");
    guest.roles = [Role::Guest].into();
    guest.permissions.clear();
    auth.insert(GUEST, guest);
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
    }
}

impl Api {
    fn rebac(&self) -> &MirroredRebac {
        &self.world.graph
    }

    async fn call(&self, method: Method, path: &str, token: &str, body: Option<Value>) -> Reply {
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
        let content_type = res
            .headers()
            .get("content-type")
            .map(|v| v.to_str().unwrap().to_owned())
            .unwrap_or_default();
        let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
        Reply {
            status,
            content_type,
            bytes,
        }
    }
}

/// Task 3.5: `drive.create_shared` from the token decides who creates shared drives; the
/// creator then organizes the drive through the graph.
#[tokio::test]
async fn members_create_shared_drives_and_guests_cannot() {
    let api = api();
    let created = api
        .call(
            Method::POST,
            "/v1/drives",
            ALICE,
            Some(json!({"name": "Team"})),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED);
    let id = created.json()["id"].as_str().unwrap().to_owned();
    let read = api
        .call(Method::GET, &format!("/v1/drives/{id}"), ALICE, None)
        .await;
    assert_eq!(read.status, StatusCode::OK);
    assert_eq!(read.json()["access"], "manage");
    assert!(api.rebac().calls() > 0, "the graph decided");

    let refused = api
        .call(
            Method::POST,
            "/v1/drives",
            GUEST,
            Some(json!({"name": "Guests"})),
        )
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert_eq!(refused.json()["code"], "forbidden");
    let denials = api.world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denials.len(), 1);
    assert_eq!(denials[0].payload["needed"], "drive.create_shared");
    let listed = api.call(Method::GET, "/v1/drives", GUEST, None).await;
    assert_eq!(listed.json()["drives"], json!([]), "nothing was created");
}

/// Task 3.6: the denied download answers 404 with a problem body, streams no byte of the file
/// and writes an audited `authz.denied` event with outcome `denied`.
#[tokio::test]
async fn a_denied_download_is_404_audited_and_carries_no_content() {
    let api = api();
    let (_, root) = api.world.personal_drive("alice").await;
    let file = seed_file(&api.world, &root, "plan.txt", &[b"launch codes"], 16).await;

    let reply = api
        .call(
            Method::GET,
            &format!("/v1/files/{}/content", file.node.id),
            MALLORY,
            None,
        )
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(reply.content_type, "application/problem+json");
    let text = String::from_utf8(reply.bytes).unwrap();
    assert!(!text.contains("launch codes"), "{text}");

    let denials = api.world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denials.len(), 1);
    let denial = &denials[0];
    assert!(denial.audited);
    assert_eq!(denial.actor.as_ref().unwrap().as_str(), "mallory");
    assert_eq!(denial.payload["operation"], "file.download");
    assert_eq!(denial.payload["outcome"], "denied");
    assert_eq!(denial.payload["target"], file.node.id.to_string());
    let payload = Value::Object(denial.payload.clone()).to_string();
    assert!(!payload.contains("launch codes") && !payload.contains("plan.txt"));

    let allowed = api
        .call(
            Method::GET,
            &format!("/v1/files/{}/content", file.node.id),
            ALICE,
            None,
        )
        .await;
    assert_eq!(allowed.status, StatusCode::OK);
    assert_eq!(allowed.bytes, b"launch codes");
}

/// Fail closed: with the graph unreachable, every route that needs a decision answers 503
/// `unavailable`, and nothing is created, changed or streamed.
///
/// Not swept: the tus upload routes (the same `create_upload` use case as the simple upload
/// below, behind tus headers) and version restore (the same node check as the version list).
/// The phase-2 sharing routes are swept by the next test.
#[tokio::test]
async fn an_unreachable_graph_is_503_on_every_authorized_route() {
    let api = api();
    let (drive, root) = api.world.personal_drive("alice").await;
    let file = seed_file(&api.world, &root, "a.txt", &[b"bytes"], 16).await;
    let (shared, _) = api.world.shared_drive("Team", "alice").await;
    let (d, r, f) = (drive.id, root.id, file.node.id);
    let sd = shared.id;
    api.world
        .add_member(sd, "bob", rustdrive_domain::DriveRole::Member)
        .await;
    let dest = api
        .call(
            Method::POST,
            "/v1/files",
            ALICE,
            Some(json!({"name": "Dest", "parentId": r.to_string(), "kind": "folder"})),
        )
        .await;
    let dest = dest.json()["id"].as_str().unwrap().to_owned();
    let start = api
        .call(Method::GET, "/v1/changes/start-cursor", ALICE, None)
        .await;
    let cursor = start.json()["cursor"].as_str().unwrap().to_owned();
    api.rebac().set_unavailable(true);

    let routes: Vec<(Method, String, Option<Value>)> = vec![
        (Method::GET, "/v1/drives".into(), None),
        (Method::GET, format!("/v1/drives/{d}"), None),
        (
            Method::PATCH,
            format!("/v1/drives/{d}"),
            Some(json!({"name": "X"})),
        ),
        (Method::GET, format!("/v1/drives/{d}/members"), None),
        (
            Method::PUT,
            format!("/v1/drives/{sd}/members/bob"),
            Some(json!({"role": "member"})),
        ),
        (Method::DELETE, format!("/v1/drives/{sd}/members/bob"), None),
        (Method::GET, format!("/v1/files/{f}"), None),
        (Method::GET, format!("/v1/files?parentId={r}"), None),
        (Method::GET, format!("/v1/files/{f}/content"), None),
        (Method::GET, format!("/v1/files/{f}/versions"), None),
        (
            Method::PATCH,
            format!("/v1/files/{f}"),
            Some(json!({"name": "b.txt"})),
        ),
        (
            Method::POST,
            "/v1/files".into(),
            Some(json!({"name": "New", "parentId": r.to_string(), "kind": "folder"})),
        ),
        (
            Method::POST,
            format!("/v1/files/{f}/copy"),
            Some(json!({"parentId": r.to_string()})),
        ),
        (
            Method::PATCH,
            format!("/v1/files/{f}"),
            Some(json!({"parentId": dest})),
        ),
        (
            Method::POST,
            format!("/v1/files?uploadType=media&name=u.json&parentId={r}"),
            Some(json!({})),
        ),
        (Method::POST, format!("/v1/files/{f}/trash"), None),
        (Method::POST, format!("/v1/files/{f}/restore"), None),
        (Method::DELETE, format!("/v1/files/{f}"), None),
        (Method::GET, format!("/v1/trash?driveId={d}"), None),
        (Method::GET, format!("/v1/changes?cursor={cursor}"), None),
    ];
    let before = api.world.uow.state().await.tree.nodes.len();
    api.assert_all_unavailable(routes).await;
    let state = api.world.uow.state().await;
    assert_eq!(state.tree.nodes.len(), before, "nothing was created");
    assert_eq!(state.tree.nodes[&f].name.as_str(), "a.txt");
    assert_eq!(state.tree.nodes[&f].parent, Some(r), "nothing was moved");
    assert!(state.tree.nodes[&f].trash.is_none());
    api.assert_no_denial().await;
}

/// Fail closed on the phase-2 sharing routes: with the graph unreachable, granting, sharing by
/// link, requesting files and listing what was shared answer 503 `unavailable`, and no grant,
/// link or file request is created, changed or removed.
#[tokio::test]
async fn an_unreachable_graph_is_503_on_every_sharing_route() {
    let api = api();
    let (_, root) = api.world.personal_drive("alice").await;
    let file = seed_file(&api.world, &root, "a.txt", &[b"bytes"], 16).await;
    let (f, r) = (file.node.id, root.id);
    for user in ["alice", "bob", "carol"] {
        api.world.join(user).await;
    }
    let grant = api
        .created_id(
            &format!("/v1/files/{f}/permissions"),
            json!({"subject": {"type": "user", "id": "bob"}, "role": "viewer"}),
            &["id"],
        )
        .await;
    let link = api
        .created_id(
            &format!("/v1/files/{f}/links"),
            json!({"role": "view"}),
            &["link", "id"],
        )
        .await;
    let request = api
        .created_id(
            &format!("/v1/folders/{r}/requests"),
            json!({"title": "Receipts"}),
            &["request", "id"],
        )
        .await;
    // Something shared with alice, so "shared with me" has a node to confirm with the graph.
    let (_, bobs_root) = api.world.personal_drive("bob").await;
    let bobs = seed_file(&api.world, &bobs_root, "b.txt", &[b"bytes"], 16).await;
    let share = api
        .call(
            Method::POST,
            &format!("/v1/files/{}/permissions", bobs.node.id),
            BOB,
            Some(json!({"subject": {"type": "user", "id": "alice"}, "role": "viewer"})),
        )
        .await;
    assert_eq!(share.status, StatusCode::CREATED);
    let listed = api
        .call(Method::GET, "/v1/shared-with-me", ALICE, None)
        .await;
    assert_eq!(listed.json()["items"].as_array().unwrap().len(), 1);
    let before = api.world.uow.state().await;
    api.rebac().set_unavailable(true);

    let routes: Vec<(Method, String, Option<Value>)> = vec![
        (Method::GET, format!("/v1/files/{f}/permissions"), None),
        (
            Method::POST,
            format!("/v1/files/{f}/permissions"),
            Some(json!({"subject": {"type": "user", "id": "carol"}, "role": "editor"})),
        ),
        (
            Method::PATCH,
            format!("/v1/files/{f}/permissions/{grant}"),
            Some(json!({"role": "commenter"})),
        ),
        (
            Method::DELETE,
            format!("/v1/files/{f}/permissions/{grant}"),
            None,
        ),
        (
            Method::POST,
            format!("/v1/files/{f}/transfer-ownership"),
            Some(json!({"newOwner": "bob"})),
        ),
        (Method::GET, format!("/v1/files/{f}/links"), None),
        (
            Method::POST,
            format!("/v1/files/{f}/links"),
            Some(json!({"role": "view"})),
        ),
        (Method::DELETE, format!("/v1/links/{link}"), None),
        (Method::GET, format!("/v1/folders/{r}/requests"), None),
        (
            Method::POST,
            format!("/v1/folders/{r}/requests"),
            Some(json!({"title": "Invoices"})),
        ),
        (
            Method::PATCH,
            format!("/v1/requests/{request}"),
            Some(json!({"closed": true})),
        ),
        (Method::DELETE, format!("/v1/requests/{request}"), None),
        (Method::GET, "/v1/shared-with-me".into(), None),
    ];
    api.assert_all_unavailable(routes).await;
    let after = api.world.uow.state().await;
    assert_eq!(after.permissions.grants, before.permissions.grants);
    assert_eq!(after.share_links.links, before.share_links.links);
    assert_eq!(after.file_requests.requests, before.file_requests.requests);
    api.assert_no_denial().await;
}

impl Api {
    /// Creates a resource as alice and returns the id found at `id_at` in the reply.
    async fn created_id(&self, path: &str, body: Value, id_at: &[&str]) -> String {
        let reply = self.call(Method::POST, path, ALICE, Some(body)).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{path}");
        let json = reply.json();
        let id = id_at.iter().fold(&json, |v, key| &v[*key]);
        id.as_str().unwrap().to_owned()
    }

    /// Every route answers alice with 503 `unavailable` as a problem document.
    async fn assert_all_unavailable(&self, routes: Vec<(Method, String, Option<Value>)>) {
        for (method, path, body) in routes {
            let reply = self.call(method.clone(), &path, ALICE, body).await;
            assert_eq!(
                reply.status,
                StatusCode::SERVICE_UNAVAILABLE,
                "{method} {path}: {}",
                String::from_utf8_lossy(&reply.bytes)
            );
            assert_eq!(reply.content_type, "application/problem+json", "{path}");
            assert_eq!(reply.json()["code"], "unavailable", "{method} {path}");
        }
    }

    async fn assert_no_denial(&self) {
        assert!(
            self.world
                .uow
                .events_of(EventKind::AuthzDenied)
                .await
                .is_empty(),
            "an outage is not a denial"
        );
    }
}
