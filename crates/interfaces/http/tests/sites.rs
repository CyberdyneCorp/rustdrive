//! Site publishing over HTTP (`/v1/folders/{folderId}/site`, `/v1/sites`; tasks 5.2, 5.6,
//! 5.7 and 5.10 of phase 6), over the in-memory fakes with every publishing port on: the
//! preview publishes nothing and carries a token, the confirmed publish answers 201, every
//! route needs a token (401) and writes need `rustdrive:write` (403 `insufficient_scope`), the
//! permission and manage access are checked, a taken slug is 409 `slug_taken`, a stale token
//! 409 `confirmation_invalid`, oversized IPFS snapshots 413, and unpublish states what it
//! means for the target.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::tenancy::TenantRouter;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::usecases::download::testing::seed_file;
use rustdrive_domain::{DriveRole, EventKind, Node, Permission, Scope};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const ALICE: &str = "alice-token";
const BOB: &str = "bob-token";
const PLAIN: &str = "plain-token";
/// alice with `drive.site.publish` but a `rustdrive:read`-only token.
const READER: &str = "reader-token";
const ADMIN: &str = "admin-token";

struct Api {
    world: FakeWorld,
    app: axum::Router,
    /// alice's folder with `index.html` and `about.html`.
    folder: Node,
    /// The root of a shared drive alice organizes and bob may only write to.
    shared: Node,
}

async fn api_with(configure: impl FnOnce(&mut FakeWorld)) -> Api {
    let mut world = FakeWorld::new();
    world.services.settings.sites.domain = Some("sites.localhost".into());
    configure(&mut world);
    let auth = FakeAuthenticator::default();
    for (token, subject) in [(ALICE, "alice"), (BOB, "bob")] {
        let mut ctx = world.ctx(subject);
        ctx.permissions.insert(Permission::PublishSite);
        auth.insert(token, ctx);
    }
    auth.insert(PLAIN, world.ctx("alice"));
    let mut reader = world.ctx("alice");
    reader.permissions.insert(Permission::PublishSite);
    reader.scopes = BTreeSet::from([Scope::Read]);
    auth.insert(READER, reader);
    auth.insert(ADMIN, world.admin_ctx("root"));
    let (_, folder) = world.personal_drive("alice").await;
    seed_file(&world, &folder, "index.html", &[b"<h1>hi</h1>"], 64).await;
    seed_file(&world, &folder, "about.html", &[b"about"], 64).await;
    let (drive, shared) = world.shared_drive("Team", "alice").await;
    world.add_member(drive.id, "bob", DriveRole::Member).await;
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
    Api {
        world,
        app,
        folder,
        shared,
    }
}

async fn api() -> Api {
    api_with(|_| {}).await
}

impl Api {
    async fn call(
        &self,
        method: Method,
        path: &str,
        bearer: &str,
        body: Option<Value>,
    ) -> (StatusCode, HeaderMap, Value) {
        self.send(method, path, Some(bearer), body).await
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        bearer: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, HeaderMap, Value) {
        let mut builder = Request::builder().method(method).uri(path);
        if let Some(bearer) = bearer {
            builder = builder.header("authorization", format!("Bearer {bearer}"));
        }
        let req = match body {
            Some(json) => builder
                .header("content-type", "application/json")
                .body(Body::from(json.to_string())),
            None => builder.body(Body::empty()),
        };
        let res = self.app.clone().oneshot(req.unwrap()).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, headers, body)
    }

    fn site_path(folder: &Node) -> String {
        format!("/v1/folders/{}/site", folder.id)
    }

    async fn post(&self, folder: &Node, bearer: &str, body: Value) -> (StatusCode, Value) {
        let path = Self::site_path(folder);
        let (status, _, body) = self.call(Method::POST, &path, bearer, Some(body)).await;
        (status, body)
    }

    /// Previews and confirms `body` as `bearer`; returns the confirmation's answer.
    async fn publish(&self, folder: &Node, bearer: &str, body: Value) -> (StatusCode, Value) {
        let (status, preview) = self.post(folder, bearer, body.clone()).await;
        assert_eq!(status, StatusCode::OK, "{preview}");
        let mut confirmed = body;
        confirmed["confirmationToken"] = preview["confirmationToken"].clone();
        self.post(folder, bearer, confirmed).await
    }
}

fn rustdrive(slug: &str) -> Value {
    json!({"target": "rustdrive", "slug": slug})
}

#[tokio::test]
async fn the_preview_shows_what_becomes_public_and_publishes_nothing() {
    let api = api().await;
    let path = Api::site_path(&api.folder);
    let (status, headers, body) = api
        .call(Method::POST, &path, ALICE, Some(rustdrive("handbook")))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(body["fileCount"], 2);
    assert_eq!(body["totalBytes"], 16);
    assert_eq!(body["skipped"], 0);
    assert_eq!(body["target"], "rustdrive");
    assert_eq!(body["url"], "https://handbook.sites.localhost");
    assert_eq!(body["permanent"], false);
    assert!(
        body["notice"]
            .as_str()
            .unwrap()
            .contains("public in plaintext")
    );
    assert!(
        body["confirmationToken"]
            .as_str()
            .is_some_and(|t| !t.is_empty())
    );
    assert!(body["expiresAt"].is_string());
    assert!(api.world.uow.state().await.sites.sites.is_empty());
    let (status, _, _) = api.call(Method::GET, &path, ALICE, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_arweave_preview_is_permanent_and_priced() {
    let api = api().await;
    api.world.arweave.set_price_per_byte(10);
    let body = json!({"target": "arweave", "slug": "forever", "arnsName": "forever"});
    let (status, body) = api.post(&api.folder, ALICE, body).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["permanent"], true);
    assert_eq!(body["cost"], "176");
    assert!(
        body["notice"]
            .as_str()
            .unwrap()
            .contains("never be removed")
    );
}

#[tokio::test]
async fn a_confirmed_publish_is_201_readable_and_listed() {
    let api = api().await;
    let (status, site) = api.publish(&api.folder, ALICE, rustdrive("handbook")).await;
    assert_eq!(status, StatusCode::CREATED, "{site}");
    assert_eq!(site["state"], "published");
    assert_eq!(site["fileCount"], 2);
    assert_eq!(site["url"], "https://handbook.sites.localhost");
    assert_eq!(site["publishedBy"], "alice");
    assert!(site["snapshotId"].is_string());

    let path = Api::site_path(&api.folder);
    let (status, _, got) = api.call(Method::GET, &path, ALICE, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(got, site);
    let (_, _, list) = api.call(Method::GET, "/v1/sites", ALICE, None).await;
    assert_eq!(list["sites"].as_array().unwrap().len(), 1);
    let (_, _, list) = api.call(Method::GET, "/v1/sites", BOB, None).await;
    assert_eq!(list["sites"].as_array().unwrap().len(), 0);
    let (_, _, list) = api.call(Method::GET, "/v1/sites", ADMIN, None).await;
    assert_eq!(list["sites"].as_array().unwrap().len(), 1);

    let events = api.world.uow.events_of(EventKind::SitePublished).await;
    assert_eq!(events.len(), 1);
    assert!(events[0].audited);
    assert_eq!(events[0].payload["fileCount"], 2);
}

#[tokio::test]
async fn every_site_route_needs_a_token_and_writes_need_the_write_scope() {
    let api = api().await;
    let path = Api::site_path(&api.folder);
    let routes = [
        (Method::POST, path.as_str(), Some(rustdrive("handbook"))),
        (Method::DELETE, path.as_str(), None),
        (Method::GET, path.as_str(), None),
        (Method::GET, "/v1/sites", None),
    ];
    for (method, route, body) in routes {
        let (status, _, got) = api.send(method.clone(), route, None, body.clone()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {route}");
        assert_eq!(got["code"], "unauthenticated", "{method} {route}");
        let (status, _, got) = api.call(method.clone(), route, READER, body).await;
        if method == Method::GET {
            assert_ne!(status, StatusCode::FORBIDDEN, "{method} {route}: {got}");
        } else {
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {route}");
            assert_eq!(got["code"], "insufficient_scope", "{method} {route}");
        }
    }
}

#[tokio::test]
async fn the_permission_and_manage_access_are_required() {
    let api = api().await;
    let (status, body) = api.post(&api.folder, PLAIN, rustdrive("handbook")).await;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("forbidden"))
    );
    let (status, body) = api.post(&api.shared, BOB, rustdrive("team")).await;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("forbidden"))
    );
    let (status, _) = api.post(&api.folder, BOB, rustdrive("handbook")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let path = Api::site_path(&api.folder);
    let (status, _, _) = api.call(Method::DELETE, &path, BOB, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_taken_slug_is_409() {
    let api = api().await;
    let (status, _) = api.publish(&api.folder, ALICE, rustdrive("handbook")).await;
    assert_eq!(status, StatusCode::CREATED);
    seed_file(&api.world, &api.shared, "index.html", &[b"team"], 64).await;
    let (status, body) = api.post(&api.shared, ALICE, rustdrive("handbook")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "slug_taken");
}

#[tokio::test]
async fn a_token_for_ten_files_is_refused_after_an_eleventh() {
    let api = api().await;
    for i in 0..8 {
        let name = format!("page{i}.html");
        seed_file(&api.world, &api.folder, &name, &[b"page"], 64).await;
    }
    let (status, preview) = api.post(&api.folder, ALICE, rustdrive("handbook")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(preview["fileCount"], 10);
    seed_file(&api.world, &api.folder, "eleventh.html", &[b"11"], 64).await;
    let mut confirmed = rustdrive("handbook");
    confirmed["confirmationToken"] = preview["confirmationToken"].clone();
    let (status, body) = api.post(&api.folder, ALICE, confirmed).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "confirmation_invalid");
    assert!(api.world.uow.state().await.sites.sites.is_empty());
}

#[tokio::test]
async fn oversized_ipfs_snapshots_are_413() {
    let api = api_with(|w| w.services.settings.sites.max_total_bytes = 10).await;
    let body = json!({"target": "ipfs", "slug": "handbook"});
    let (status, body) = api.post(&api.folder, ALICE, body).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
}

#[tokio::test]
async fn unknown_fields_are_refused() {
    let api = api().await;
    let body = json!({"target": "rustdrive", "slug": "handbook", "fileCount": 1});
    let (status, _) = api.post(&api.folder, ALICE, body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn unpublish_states_what_it_means_for_the_target() {
    let api = api().await;
    api.publish(&api.folder, ALICE, rustdrive("handbook")).await;
    let path = Api::site_path(&api.folder);
    let (status, _, body) = api.call(Method::DELETE, &path, ALICE, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["site"]["state"], "unpublished");
    assert!(body["site"]["unpublishedAt"].is_string());
    assert!(body["notice"].as_str().unwrap().contains("60 seconds"));
    let (status, _, _) = api.call(Method::GET, &path, ALICE, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let events = api.world.uow.events_of(EventKind::SiteUnpublished).await;
    assert_eq!(events.len(), 1);
    assert!(events[0].audited);

    let (status, _, _) = api.call(Method::DELETE, &path, ALICE, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn ipfs_and_arweave_need_their_mode() {
    let world = FakeWorld::new();
    let auth = FakeAuthenticator::default();
    auth.insert(ADMIN, world.admin_ctx("root"));
    let (_, folder) = world.personal_drive("root").await;
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services.clone())),
    };
    // No publishing layer: every mode is off, and this node has no sites domain.
    let api = Api {
        app: router(health, state),
        world,
        shared: folder.clone(),
        folder,
    };
    for target in ["rustdrive", "ipfs", "arweave"] {
        let body = json!({"target": target, "slug": "handbook"});
        let (status, body) = api.post(&api.folder, ADMIN, body).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{target}: {body}");
    }
}
