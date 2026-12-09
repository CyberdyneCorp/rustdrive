//! Labels over HTTP (tasks 3.1 to 3.3): the catalog (`/v1/labels`) and labels on files
//! (`/v1/files/{id}/labels/{labelId}`), over the in-memory fakes.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::usecases::download::testing::seed_file;
use rustdrive_domain::{Access, Node, Role};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const ALICE: &str = "alice-token";
const ADMIN: &str = "admin-token";
const VIC: &str = "vic-token";
const GUEST: &str = "guest-token";
const UNKNOWN: &str = "00000000-0000-0000-0000-00000000beef";

/// Alice's drive with `report.txt`; Vic only reads it.
struct Api {
    app: axum::Router,
    file: Node,
}

async fn api() -> Api {
    let world = FakeWorld::new();
    let auth = FakeAuthenticator::default();
    auth.insert(ALICE, world.ctx("alice"));
    auth.insert(ADMIN, world.admin_ctx("root"));
    auth.insert(VIC, world.ctx("vic"));
    let mut guest = world.ctx("gina");
    guest.roles = [Role::Guest].into();
    guest.permissions = rustdrive_application::auth::roles::permissions_for(&guest.roles);
    auth.insert(GUEST, guest);
    let (drive, root) = world.personal_drive("alice").await;
    world.authz.grant_drive("vic", drive.id, Access::Read);
    let file = seed_file(&world, &root, "report.txt", &[b"numbers"], 1024)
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
    Api {
        app: router(health, state),
        file,
    }
}

struct Reply {
    status: StatusCode,
    body: Value,
}

impl Api {
    async fn call(&self, method: Method, path: &str, bearer: &str, body: Option<Value>) -> Reply {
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
        let res = self.app.clone().oneshot(req.unwrap()).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        Reply {
            status,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        }
    }

    async fn create(&self, bearer: &str, name: &str) -> Reply {
        let body = json!({"name": name, "color": "#2E7D32"});
        self.call(Method::POST, "/v1/labels", bearer, Some(body))
            .await
    }

    async fn label_id(&self, name: &str) -> String {
        let reply = self.create(ALICE, name).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
        reply.body["id"].as_str().unwrap().to_owned()
    }

    fn on_file(&self, label: &str) -> String {
        format!("/v1/files/{}/labels/{label}", self.file.id)
    }

    async fn names(&self, query: &str) -> (Vec<String>, Option<String>) {
        let reply = self
            .call(Method::GET, &format!("/v1/labels{query}"), VIC, None)
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let names = reply.body["labels"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["name"].as_str().unwrap().to_owned())
            .collect();
        let next = reply.body["nextPageToken"].as_str().map(str::to_owned);
        (names, next)
    }
}

fn code(reply: &Reply) -> &str {
    reply.body["code"].as_str().unwrap_or_default()
}

#[tokio::test]
async fn the_catalog_is_created_listed_and_paged_by_name() {
    let api = api().await;
    let reply = api.create(ALICE, "finance").await;
    assert_eq!(reply.status, StatusCode::CREATED);
    assert_eq!(reply.body["name"], "finance");
    assert_eq!(reply.body["color"], "#2e7d32");
    assert_eq!(reply.body["createdBy"], "alice");
    assert!(reply.body["createdAt"].is_string());
    for name in ["Legal", "alpha"] {
        api.label_id(name).await;
    }

    let (first, next) = api.names("?pageSize=2").await;
    assert_eq!(first, ["alpha", "finance"]);
    let (rest, next) = api
        .names(&format!("?pageSize=2&pageToken={}", next.unwrap()))
        .await;
    assert_eq!((rest, next), (vec!["Legal".to_owned()], None));
}

#[tokio::test]
async fn duplicates_guests_and_invalid_labels_are_refused() {
    let api = api().await;
    api.label_id("finance").await;
    let reply = api.create(ALICE, "FINANCE").await;
    assert_eq!(reply.status, StatusCode::CONFLICT);
    assert_eq!(code(&reply), "name_conflict");
    let reply = api.create(GUEST, "legal").await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    let reply = api.create(ALICE, "two words").await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    let (names, _) = api.names("").await;
    assert_eq!(names, ["finance"]);
}

#[tokio::test]
async fn only_an_admin_renames_recolors_and_deletes() {
    let api = api().await;
    let id = api.label_id("finance").await;
    let path = format!("/v1/labels/{id}");
    let recolor = json!({"name": "Finance", "color": "#000000"});

    let reply = api
        .call(Method::PATCH, &path, ALICE, Some(recolor.clone()))
        .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(code(&reply), "insufficient_scope");
    let reply = api.call(Method::DELETE, &path, ALICE, None).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);

    let reply = api.call(Method::PATCH, &path, ADMIN, Some(recolor)).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["name"], "Finance");
    assert_eq!(reply.body["color"], "#000000");
    assert_eq!(reply.body["id"], id.as_str());

    let reply = api.call(Method::DELETE, &path, ADMIN, None).await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    let reply = api.call(Method::DELETE, &path, ADMIN, None).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(api.names("").await.0.len(), 0);
}

#[tokio::test]
async fn unknown_and_malformed_label_ids() {
    let api = api().await;
    let reply = api
        .call(
            Method::DELETE,
            &format!("/v1/labels/{UNKNOWN}"),
            ADMIN,
            None,
        )
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let reply = api
        .call(Method::DELETE, "/v1/labels/not-a-uuid", ADMIN, None)
        .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    let reply = api
        .call(Method::PUT, &api.on_file(UNKNOWN), ALICE, None)
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let reply = api
        .call(Method::PUT, &api.on_file("finance"), ALICE, None)
        .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "labels go by ID");
}

#[tokio::test]
async fn an_editor_labels_a_file_and_a_viewer_cannot() {
    let api = api().await;
    let id = api.label_id("finance").await;
    let path = api.on_file(&id);
    for _ in 0..2 {
        let reply = api.call(Method::PUT, &path, ALICE, None).await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
    }
    for method in [Method::PUT, Method::DELETE] {
        let reply = api.call(method, &path, VIC, None).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
    }
    for _ in 0..2 {
        let reply = api.call(Method::DELETE, &path, ALICE, None).await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT);
    }
}

#[tokio::test]
async fn the_change_feed_reports_label_changes_as_system_labels_metadata() {
    let api = api().await;
    let id = api.label_id("finance").await;
    let start = api
        .call(Method::GET, "/v1/changes/start-cursor", VIC, None)
        .await;
    let cursor = start.body["cursor"].as_str().unwrap().to_owned();
    api.call(Method::PUT, &api.on_file(&id), ALICE, None).await;
    api.call(Method::DELETE, &api.on_file(&id), ALICE, None)
        .await;

    let feed = api
        .call(
            Method::GET,
            &format!("/v1/changes?cursor={cursor}"),
            VIC,
            None,
        )
        .await;
    assert_eq!(feed.status, StatusCode::OK, "{}", feed.body);
    let changes = feed.body["changes"].as_array().unwrap();
    let seen: Vec<(&str, &str, &str)> = changes
        .iter()
        .map(|c| {
            (
                c["kind"].as_str().unwrap(),
                c["fields"]["namespace"].as_str().unwrap(),
                c["fields"]["change"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            ("metadata.updated", "system.labels", "attached"),
            ("metadata.updated", "system.labels", "detached"),
        ],
        "catalog events stay out of the feed"
    );
    for c in changes {
        assert_eq!(c["fileId"], api.file.id.to_string());
        assert_eq!(c["fields"]["label"], id.as_str());
    }
}
