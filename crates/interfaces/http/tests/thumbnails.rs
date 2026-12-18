//! Thumbnails over HTTP (change `thumbnails-previews`, tasks 4.1 and 4.2), over the in-memory
//! fakes: `GET /v1/files/{id}/thumbnail` with the answers and headers of TH9, `hasThumbnail`
//! on files and public nodes, and `GET /v1/s/{token}/thumbnail` under the link's own checks
//! (TH10).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::thumbnail_renderer::FAKE_JPEG;
use rustdrive_application::fakes::{FakeAuthenticator, FakeThumbnailRenderer, FakeWorld};
use rustdrive_application::jobs::Finished;
use rustdrive_application::ports::Clock;
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::usecases::download::testing::{SeededFile, seed_file};
use rustdrive_application::usecases::thumbnails::THUMBNAIL_KIND;
use rustdrive_application::usecases::thumbnails::testing::{
    PNG, run_thumbnail_jobs, seed_photo, turn_on,
};
use rustdrive_application::usecases::tree::{CreateFolder, create_folder};
use rustdrive_application::usecases::upload::testing::upload_bytes;
use rustdrive_application::{RequestContext, UnitOfWork};
use rustdrive_domain::{DriveRole, EventKind, Node, Scope, SubjectId};
use rustdrive_http::client_ip::{self, parse_proxy};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;
use tower::ServiceExt;

const ALICE: &str = "alice-token";
const MALLORY: &str = "mallory-token";
const VIC: &str = "vic-token";
const CARL: &str = "carl-token";
/// Alice, with the write scope only.
const WRITE_ONLY: &str = "write-only-token";
const PROXY: &str = "10.0.0.1:443";

/// Alice's drive: `root/{photo.png, notes.txt, A/{inside.png}}`.
struct Api {
    world: FakeWorld,
    app: axum::Router,
    root: Node,
    a: Node,
    photo: SeededFile,
    notes: SeededFile,
    inside: SeededFile,
    renderer: Arc<FakeThumbnailRenderer>,
}

async fn api() -> Api {
    api_with(true).await
}

/// The fixture with thumbnails on or off.
async fn api_with(on: bool) -> Api {
    let mut world = FakeWorld::new();
    if on {
        turn_on(&mut world);
    } else {
        world.services.settings.thumbnails.enabled = false;
        world.services.settings.thumbnails.decoder = Some(1);
    }
    let auth = FakeAuthenticator::default();
    auth.insert(ALICE, world.ctx("alice"));
    auth.insert(MALLORY, world.ctx("mallory"));
    auth.insert(VIC, world.ctx("vic"));
    auth.insert(CARL, world.ctx("carl"));
    let mut write_only: RequestContext = world.ctx("alice");
    write_only.scopes = [Scope::Write].into();
    auth.insert(WRITE_ONLY, write_only);
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services.clone())),
    };
    let (_, root) = world.personal_drive("alice").await;
    let photo = seed_photo(&world, &root, "photo.png").await;
    let notes = seed_file(&world, &root, "notes.txt", &[b"hello"], 64).await;
    let a = folder(&world, "alice", &root, "A").await;
    let inside = seed_photo(&world, &a, "inside.png").await;
    let trusted = vec![parse_proxy("10.0.0.0/8").unwrap()];
    Api {
        app: client_ip::layer(router(health, state), trusted),
        world,
        root,
        a,
        photo,
        notes,
        inside,
        renderer: Arc::new(FakeThumbnailRenderer::default()),
    }
}

async fn folder(world: &FakeWorld, who: &str, parent: &Node, name: &str) -> Node {
    let cmd = CreateFolder {
        parent: parent.id,
        name: name.into(),
    };
    create_folder(&world.services, &world.ctx(who), cmd)
        .await
        .unwrap()
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn header(&self, name: &str) -> &str {
        self.headers.get(name).map_or("", |v| v.to_str().unwrap())
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    fn code(&self) -> Value {
        self.json()["code"].clone()
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// A 200 with the picture and the headers every thumbnail carries.
    fn assert_picture(&self, cache: &str) {
        assert_eq!(self.status, StatusCode::OK, "{}", self.text());
        assert_eq!(self.body, FAKE_JPEG);
        assert_eq!(self.header("content-type"), "image/jpeg");
        assert_eq!(self.header("x-content-type-options"), "nosniff");
        assert_eq!(self.header("cache-control"), cache);
        assert_eq!(self.header("content-length"), FAKE_JPEG.len().to_string());
    }

    /// A 202 asking to come back in a second, stored by nobody.
    fn assert_pending(&self) {
        assert_eq!(self.status, StatusCode::ACCEPTED, "{}", self.text());
        assert_eq!(self.header("retry-after"), "1");
        assert_eq!(self.header("cache-control"), "no-store");
        assert_eq!(self.body, b"");
    }

    fn assert_problem(&self, status: StatusCode, code: &str) {
        assert_eq!(self.status, status, "{}", self.text());
        assert_eq!(self.code(), code, "{}", self.text());
    }
}

impl Api {
    async fn send(&self, req: Request<Body>) -> Reply {
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let body = res.into_body().collect().await.unwrap().to_bytes().to_vec();
        Reply {
            status,
            headers,
            body,
        }
    }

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
        self.send(req.unwrap()).await
    }

    async fn get(&self, path: &str, bearer: &str, headers: &[(&str, &str)]) -> Reply {
        let mut req = Request::get(path).header("authorization", format!("Bearer {bearer}"));
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        self.send(req.body(Body::empty()).unwrap()).await
    }

    /// `GET /v1/files/{node}/thumbnail` as `bearer`.
    async fn thumbnail(&self, node: &Node, bearer: &str, headers: &[(&str, &str)]) -> Reply {
        let path = format!("/v1/files/{}/thumbnail", node.id);
        self.get(&path, bearer, headers).await
    }

    /// An anonymous request through a trusted proxy.
    async fn public(&self, path: &str, headers: &[(&str, &str)]) -> Reply {
        let mut req = Request::get(path).header("x-forwarded-for", "198.51.100.1");
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        let mut req = req.body(Body::empty()).unwrap();
        let peer: SocketAddr = PROXY.parse().unwrap();
        req.extensions_mut().insert(ConnectInfo(peer));
        self.send(req).await
    }

    /// `GET /v1/s/{token}/thumbnail?nodeId={node}`.
    async fn link_thumbnail(&self, token: &str, node: &Node, headers: &[(&str, &str)]) -> Reply {
        let path = format!("/v1/s/{token}/thumbnail?nodeId={}", node.id);
        self.public(&path, headers).await
    }

    /// A link on `node` created by `bearer`; its token.
    async fn link(&self, node: &Node, bearer: &str, body: Value) -> String {
        let path = format!("/v1/files/{}/links", node.id);
        let reply = self.call(Method::POST, &path, bearer, Some(body)).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
        reply.json()["token"].as_str().unwrap().to_owned()
    }

    /// Runs the queued `thumbnail` jobs with the fake decoder.
    async fn make(&self) -> Vec<Finished> {
        run_thumbnail_jobs(&self.world, self.renderer.clone()).await
    }

    /// Asks for `node`'s thumbnail as Alice, makes it, and returns the picture's reply.
    async fn made(&self, node: &Node) -> Reply {
        self.thumbnail(node, ALICE, &[]).await.assert_pending();
        assert_eq!(self.make().await, [Finished::Succeeded]);
        self.thumbnail(node, ALICE, &[]).await
    }

    async fn thumbnail_jobs(&self) -> usize {
        let state = self.world.uow.state().await;
        let jobs = state.jobs.jobs.values();
        jobs.filter(|j| j.kind == THUMBNAIL_KIND).count()
    }

    /// Every stored event, as `(kind, audited)`.
    async fn events(&self) -> Vec<(EventKind, bool)> {
        let state = self.world.uow.state().await;
        let events = state.events.events.iter();
        events.map(|e| (e.kind, e.audited)).collect()
    }

    /// The downloads counted on the only link.
    async fn link_downloads(&self) -> u32 {
        let state = self.world.uow.state().await;
        let links: Vec<_> = state.share_links.links.values().collect();
        assert_eq!(links.len(), 1);
        links[0].downloads
    }
}

// --- GET /v1/files/{id}/thumbnail (4.1) ------------------------------------------------------

#[tokio::test]
async fn a_photo_answers_202_then_the_picture_with_the_headers_of_th9() {
    let api = api().await;
    let first = api.thumbnail(&api.photo.node, ALICE, &[]).await;
    first.assert_pending();
    assert_eq!(api.thumbnail_jobs().await, 1);
    api.thumbnail(&api.photo.node, ALICE, &[])
        .await
        .assert_pending();
    assert_eq!(api.thumbnail_jobs().await, 1, "one job per content");

    assert_eq!(api.make().await, [Finished::Succeeded]);
    let reply = api.thumbnail(&api.photo.node, ALICE, &[]).await;
    reply.assert_picture("private, no-cache");
    let tag = reply.header("etag");
    assert!(tag.starts_with('"') && tag.ends_with('"'), "{tag}");
    assert!(
        tag.contains(&api.photo.current().id.as_uuid().simple().to_string()),
        "the tag names the version: {tag}"
    );
    assert!(!reply.headers.contains_key("content-disposition"));
}

#[tokio::test]
async fn an_unchanged_picture_answers_304_without_reading_storage() {
    let api = api().await;
    let made = api.made(&api.photo.node).await;
    let tag = made.header("etag").to_owned();
    let gets = api.world.blobs.calls().gets;

    let reply = api
        .thumbnail(&api.photo.node, ALICE, &[("if-none-match", &tag)])
        .await;
    assert_eq!(reply.status, StatusCode::NOT_MODIFIED, "{}", reply.text());
    assert_eq!(reply.header("etag"), tag);
    assert_eq!(reply.header("cache-control"), "private, no-cache");
    assert_eq!(reply.body, b"");
    assert_eq!(api.world.blobs.calls().gets, gets, "no storage read");

    let stale = api
        .thumbnail(&api.photo.node, ALICE, &[("if-none-match", "\"other\"")])
        .await;
    stale.assert_picture("private, no-cache");
}

#[tokio::test]
async fn a_token_without_the_read_scope_is_403() {
    let api = api().await;
    let reply = api.thumbnail(&api.photo.node, WRITE_ONLY, &[]).await;
    reply.assert_problem(StatusCode::FORBIDDEN, "insufficient_scope");
    assert_eq!(api.thumbnail_jobs().await, 0);
}

#[tokio::test]
async fn a_caller_without_access_gets_an_audited_404_never_a_304() {
    let api = api().await;
    let tag = api.made(&api.photo.node).await.header("etag").to_owned();
    let reply = api
        .thumbnail(&api.photo.node, MALLORY, &[("if-none-match", &tag)])
        .await;
    reply.assert_problem(StatusCode::NOT_FOUND, "not_found");
    let denials = api.world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denials.len(), 1);
    assert!(denials[0].audited);
}

#[tokio::test]
async fn revoked_access_answers_404_to_a_stored_tag() {
    let api = api().await;
    let (drive, root) = api.world.shared_drive("Team", "alice").await;
    api.world
        .add_member(drive.id, "vic", DriveRole::Member)
        .await;
    let photo = seed_photo(&api.world, &root, "team.png").await.node;
    api.thumbnail(&photo, VIC, &[]).await.assert_pending();
    api.make().await;
    let stored = api.thumbnail(&photo, VIC, &[]).await;
    stored.assert_picture("private, no-cache");
    let tag = stored.header("etag").to_owned();

    {
        let state = api.world.uow.shared_state();
        let mut state = state.lock().await;
        state
            .drives
            .members
            .remove(&(drive.id, SubjectId::new("vic")));
    }
    let reply = api.thumbnail(&photo, VIC, &[("if-none-match", &tag)]).await;
    reply.assert_problem(StatusCode::NOT_FOUND, "not_found");
}

#[tokio::test]
async fn files_without_a_thumbnail_answer_404_no_thumbnail_and_queue_nothing() {
    let api = api().await;
    let reply = api.thumbnail(&api.notes.node, ALICE, &[]).await;
    reply.assert_problem(StatusCode::NOT_FOUND, "no_thumbnail");
    let missing = format!("/v1/files/{}/thumbnail", uuid::Uuid::from_u128(77));
    let unknown = api.get(&missing, ALICE, &[]).await;
    unknown.assert_problem(StatusCode::NOT_FOUND, "not_found");

    let off = api_with(false).await;
    let reply = off.thumbnail(&off.photo.node, ALICE, &[]).await;
    reply.assert_problem(StatusCode::NOT_FOUND, "no_thumbnail");
    assert_eq!(api.thumbnail_jobs().await, 0);
    assert_eq!(off.thumbnail_jobs().await, 0);
}

#[tokio::test]
async fn shredded_content_answers_410_content_destroyed() {
    let api = api().await;
    api.made(&api.photo.node)
        .await
        .assert_picture("private, no-cache");
    let mut tx = api.world.uow.begin().await.unwrap();
    tx.blobs()
        .destroy(api.world.tenant(), api.photo.current().blob)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let reply = api.thumbnail(&api.photo.node, ALICE, &[]).await;
    reply.assert_problem(StatusCode::GONE, "content_destroyed");
}

#[tokio::test]
async fn identical_files_get_different_tags() {
    let api = api().await;
    let ctx = api.world.ctx("alice");
    let one = upload_bytes(&api.world, &ctx, api.root.id, "one.png", PNG).await;
    let two = upload_bytes(&api.world, &ctx, api.root.id, "two.png", PNG).await;
    api.thumbnail(&one.node, ALICE, &[]).await.assert_pending();
    api.thumbnail(&two.node, ALICE, &[]).await.assert_pending();
    api.make().await;
    let one = api.thumbnail(&one.node, ALICE, &[]).await;
    let two = api.thumbnail(&two.node, ALICE, &[]).await;
    one.assert_picture("private, no-cache");
    two.assert_picture("private, no-cache");
    assert_ne!(one.header("etag"), two.header("etag"));
}

#[tokio::test]
async fn files_carry_has_thumbnail() {
    let api = api().await;
    let get = |node: &Node| format!("/v1/files/{}", node.id);
    let photo = api.get(&get(&api.photo.node), ALICE, &[]).await.json();
    assert_eq!(photo["hasThumbnail"], true);
    let notes = api.get(&get(&api.notes.node), ALICE, &[]).await.json();
    assert_eq!(notes["hasThumbnail"], false);
    let folder = api.get(&get(&api.a), ALICE, &[]).await.json();
    assert_eq!(folder["hasThumbnail"], false);

    let list = format!("/v1/files?parentId={}", api.root.id);
    let listed = api.get(&list, ALICE, &[]).await.json();
    let flags: Vec<(String, bool)> = listed["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            let name = f["name"].as_str().unwrap().to_owned();
            (name, f["hasThumbnail"].as_bool().unwrap())
        })
        .collect();
    assert_eq!(
        flags,
        [
            ("A".to_owned(), false),
            ("notes.txt".to_owned(), false),
            ("photo.png".to_owned(), true)
        ]
    );

    let off = api_with(false).await;
    let photo = off.get(&get(&off.photo.node), ALICE, &[]).await.json();
    assert_eq!(photo["hasThumbnail"], false, "turned off");
}

// --- GET /v1/s/{token}/thumbnail (4.2) -------------------------------------------------------

#[tokio::test]
async fn a_link_without_a_cap_shows_thumbnails_without_counting_or_auditing() {
    let api = api().await;
    let token = api.link(&api.root, ALICE, json!({"role": "view"})).await;
    let opened = api.public(&format!("/v1/s/{token}"), &[]).await;
    assert_eq!(opened.status, StatusCode::OK, "{}", opened.text());
    let opened = opened.json();
    assert_eq!(opened["node"]["hasThumbnail"], false, "a folder");
    let children = opened["children"].as_array().unwrap();
    let flag = |name: &str| {
        let child = children.iter().find(|c| c["name"] == name).unwrap();
        child["hasThumbnail"].as_bool().unwrap()
    };
    assert!(flag("photo.png"));
    assert!(!flag("notes.txt"));

    let events = api.events().await;
    api.link_thumbnail(&token, &api.photo.node, &[])
        .await
        .assert_pending();
    assert_eq!(api.make().await, [Finished::Succeeded]);
    for _ in 0..10 {
        let reply = api.link_thumbnail(&token, &api.photo.node, &[]).await;
        reply.assert_picture("no-store");
        assert!(!reply.headers.contains_key("etag"));
    }
    assert_eq!(api.link_downloads().await, 0, "not a download");
    assert_eq!(api.events().await, events, "no event and no audit entry");
}

#[tokio::test]
async fn a_capped_link_shows_no_thumbnail() {
    let api = api().await;
    let token = api
        .link(&api.root, ALICE, json!({"role": "view", "maxDownloads": 3}))
        .await;
    let opened = api.public(&format!("/v1/s/{token}"), &[]).await.json();
    let children = opened["children"].as_array().unwrap();
    assert!(children.iter().all(|c| c["hasThumbnail"] == false));
    let single = api
        .public(&format!("/v1/s/{token}?nodeId={}", api.photo.node.id), &[])
        .await
        .json();
    assert_eq!(single["node"]["hasThumbnail"], false);

    let reply = api.link_thumbnail(&token, &api.photo.node, &[]).await;
    reply.assert_problem(StatusCode::NOT_FOUND, "no_thumbnail");
    assert_eq!(api.thumbnail_jobs().await, 0);
    assert_eq!(api.link_downloads().await, 0);
}

#[tokio::test]
async fn a_password_link_needs_its_password() {
    let api = api().await;
    let token = api
        .link(
            &api.root,
            ALICE,
            json!({"role": "view", "password": "hunter2"}),
        )
        .await;
    let missing = api.link_thumbnail(&token, &api.photo.node, &[]).await;
    missing.assert_problem(StatusCode::UNAUTHORIZED, "password_required");
    assert_eq!(api.thumbnail_jobs().await, 0);
    let right = [("rustdrive-link-password", "hunter2")];
    api.link_thumbnail(&token, &api.photo.node, &right)
        .await
        .assert_pending();
}

#[tokio::test]
async fn an_expired_link_is_gone() {
    let api = api().await;
    let at = api.world.clock.now() + Duration::from_hours(1);
    let body = json!({"role": "view", "expiresAt": at.format(&Rfc3339).unwrap()});
    let token = api.link(&api.root, ALICE, body).await;
    api.link_thumbnail(&token, &api.photo.node, &[])
        .await
        .assert_pending();
    api.world.clock.advance(Duration::from_hours(1));
    let gone = api.link_thumbnail(&token, &api.photo.node, &[]).await;
    gone.assert_problem(StatusCode::GONE, "link_gone");
}

#[tokio::test]
async fn a_file_outside_the_linked_folder_is_not_found() {
    let api = api().await;
    let token = api.link(&api.a, ALICE, json!({"role": "view"})).await;
    api.link_thumbnail(&token, &api.inside.node, &[])
        .await
        .assert_pending();
    let outside = api.link_thumbnail(&token, &api.photo.node, &[]).await;
    outside.assert_problem(StatusCode::NOT_FOUND, "not_found");
}

#[tokio::test]
async fn a_link_whose_creator_lost_manage_is_gone() {
    let api = api().await;
    let (drive, root) = api.world.shared_drive("Team", "olga").await;
    api.world
        .add_member(drive.id, "carl", DriveRole::Organizer)
        .await;
    let photo = seed_photo(&api.world, &root, "team.png").await.node;
    let token = api.link(&root, CARL, json!({"role": "view"})).await;
    api.link_thumbnail(&token, &photo, &[])
        .await
        .assert_pending();

    api.world
        .add_member(drive.id, "carl", DriveRole::Member)
        .await;
    let gone = api.link_thumbnail(&token, &photo, &[]).await;
    gone.assert_problem(StatusCode::GONE, "link_gone");
}
