//! `/v1/files/{fileId}/annotations`: create on the current version, list with the `versionId`
//! and `resolved` filters, author-only edits, resolve and reopen by any commenter, delete by
//! the author or a manager; 404 without access and 403 without the needed access (A15); the
//! `annotation.*` events in the change feed, without bodies. Files are real simple uploads
//! over the in-memory fakes.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::usecases::upload::testing::{provision_keys, upload_bytes, upload_to};
use rustdrive_domain::{Access, Node, UploadTarget};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const ALICE: &str = "alice-token";
const BOB: &str = "bob-token";
const CAROL: &str = "carol-token";
const READER: &str = "reader-token";
const EVE: &str = "eve-token";

struct Api {
    world: FakeWorld,
    app: axum::Router,
    root: Node,
    file: Node,
}

/// Alice's personal drive with `report.txt`. Bob may write, Carol comment and Rita read; Eve
/// has no access.
async fn api() -> Api {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    let auth = FakeAuthenticator::default();
    for (token, who) in [
        (ALICE, "alice"),
        (BOB, "bob"),
        (CAROL, "carol"),
        (READER, "rita"),
        (EVE, "eve"),
    ] {
        auth.insert(token, world.ctx(who));
    }
    let (drive, root) = world.personal_drive("alice").await;
    world.authz.grant_drive("bob", drive.id, Access::Write);
    world.authz.grant_drive("carol", drive.id, Access::Comment);
    world.authz.grant_drive("rita", drive.id, Access::Read);
    let file = upload_bytes(&world, &world.ctx("alice"), root.id, "report.txt", b"v1")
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
        world,
        app: router(health, state),
        root,
        file,
    }
}

fn bbox() -> Value {
    json!({"type": "bbox", "page": 3, "x": 0.12, "y": 0.4, "w": 0.2, "h": 0.05})
}

impl Api {
    fn path(&self, rest: &str) -> String {
        format!("/v1/files/{}/annotations{rest}", self.file.id)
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

    /// Creates an annotation as `token`; returns its id.
    async fn create(&self, token: &str, text: &str) -> String {
        let request = json!({"anchor": bbox(), "body": {"text": text}});
        let (status, body) = self
            .call(Method::POST, &self.path(""), token, Some(request))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["id"].as_str().unwrap().to_owned()
    }

    async fn patch(&self, token: &str, id: &str, change: Value) -> (StatusCode, Value) {
        let path = self.path(&format!("/{id}"));
        self.call(Method::PATCH, &path, token, Some(change)).await
    }

    /// The ids listed with `query`.
    async fn listed(&self, query: &str) -> Vec<String> {
        let path = format!("{}?{query}", self.path(""));
        let (status, body) = self.call(Method::GET, &path, READER, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["annotations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["id"].as_str().unwrap().to_owned())
            .collect()
    }

    async fn start_cursor(&self) -> String {
        let (status, body) = self
            .call(Method::GET, "/v1/changes/start-cursor", READER, None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["cursor"].as_str().unwrap().to_owned()
    }

    async fn changes(&self, cursor: &str) -> Vec<Value> {
        let path = format!("/v1/changes?cursor={cursor}");
        let (status, body) = self.call(Method::GET, &path, READER, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["changes"].as_array().unwrap().clone()
    }
}

#[tokio::test]
async fn a_commenter_annotates_the_current_version() {
    let api = api().await;
    let request = json!({"anchor": bbox(), "body": {"text": "typo", "color": "#ff0"}});
    let (status, body) = api
        .call(Method::POST, &api.path(""), CAROL, Some(request))
        .await;

    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["fileId"], api.file.id.to_string());
    assert_eq!(
        body["versionId"],
        api.file.current_version.unwrap().to_string()
    );
    assert_eq!(body["onCurrentVersion"], true);
    assert_eq!(body["anchor"], bbox());
    assert_eq!(body["body"], json!({"text": "typo", "color": "#ff0"}));
    assert_eq!(body["author"], "carol");
    assert!(body["createdAt"].is_string());
    assert!(body["editedAt"].is_null());
    assert!(body.get("resolution").is_none());

    let id = body["id"].as_str().unwrap();
    let (status, got) = api
        .call(Method::GET, &api.path(&format!("/{id}")), READER, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(got, body);
}

#[tokio::test]
async fn readers_cannot_annotate_and_strangers_find_nothing() {
    let api = api().await;
    let request = json!({"anchor": bbox(), "body": {}});
    for (token, expected) in [
        (READER, StatusCode::FORBIDDEN),
        (EVE, StatusCode::NOT_FOUND),
    ] {
        let (status, body) = api
            .call(Method::POST, &api.path(""), token, Some(request.clone()))
            .await;
        assert_eq!(status, expected, "{body}");
    }
    let (status, _) = api.call(Method::GET, &api.path(""), EVE, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn bad_anchors_are_422_and_bad_bodies_400_or_413() {
    let api = api().await;
    let cases = [
        (
            json!({"type": "time_range", "start_ms": 5000, "end_ms": 1000}),
            json!({}),
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_anchor",
        ),
        (
            json!({"type": "bbox", "page": 1, "x": 0.9, "y": 0, "w": 0.5, "h": 0.1}),
            json!({}),
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_anchor",
        ),
        (
            json!({"type": "text_range", "start": 0, "end": 1}),
            json!("typo"),
            StatusCode::BAD_REQUEST,
            "invalid_request",
        ),
        (
            json!({"type": "text_range", "start": 0, "end": 1}),
            json!({"t": "x".repeat(33 * 1024)}),
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
        ),
    ];
    for (anchor, body, status, code) in cases {
        let request = json!({"anchor": anchor, "body": body});
        let (got, problem) = api
            .call(Method::POST, &api.path(""), ALICE, Some(request))
            .await;
        assert_eq!((got, problem["code"].as_str()), (status, Some(code)));
    }
    let folder = format!("/v1/files/{}/annotations", api.root.id);
    let request = json!({"anchor": bbox(), "body": {}});
    let (status, problem) = api.call(Method::POST, &folder, ALICE, Some(request)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{problem}");
}

#[tokio::test]
async fn annotations_survive_version_2_and_filter_by_version_and_state() {
    let api = api().await;
    let v1 = api.file.current_version.unwrap().to_string();
    let first = api.create(ALICE, "on v1").await;
    let target = UploadTarget::NewVersion { file: api.file.id };
    upload_to(&api.world, &api.world.ctx("alice"), target, b"v2").await;
    api.world.clock.advance(Duration::from_secs(1));
    let second = api.create(CAROL, "on v2").await;

    let (status, body) = api.call(Method::GET, &api.path(""), READER, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let listed = body["annotations"].as_array().unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0]["id"], first.as_str());
    assert_eq!(listed[0]["versionId"], v1.as_str());
    assert_eq!(listed[0]["onCurrentVersion"], false);
    assert_eq!(listed[1]["onCurrentVersion"], true);

    assert_eq!(
        api.listed(&format!("versionId={v1}")).await,
        std::slice::from_ref(&first)
    );
    let (status, _) = api.patch(BOB, &second, json!({"resolved": true})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(api.listed("resolved=false").await, [first]);
    assert_eq!(api.listed("resolved=true").await, [second]);
}

#[tokio::test]
async fn pages_with_tokens_bound_to_the_file_and_filters() {
    let api = api().await;
    for n in 0..3 {
        api.create(ALICE, &format!("n{n}")).await;
        api.world.clock.advance(Duration::from_secs(1));
    }
    let (status, body) = api
        .call(Method::GET, &api.path("?pageSize=2"), READER, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["annotations"].as_array().unwrap().len(), 2);
    let token = body["nextPageToken"].as_str().unwrap().to_owned();

    let next = api.path(&format!("?pageSize=2&pageToken={token}"));
    let (status, body) = api.call(Method::GET, &next, READER, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["annotations"][0]["body"]["text"], "n2");
    assert!(body.get("nextPageToken").is_none());

    let other_filter = api.path(&format!("?resolved=false&pageToken={token}"));
    let (status, _) = api.call(Method::GET, &other_filter, READER, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn only_the_author_edits_and_any_commenter_resolves_or_reopens() {
    let api = api().await;
    let id = api.create(CAROL, "typo").await;

    let (status, body) = api.patch(ALICE, &id, json!({"body": {"text": "x"}})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = api.patch(READER, &id, json!({"resolved": true})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, _) = api.patch(EVE, &id, json!({"resolved": true})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = api
        .patch(CAROL, &id, json!({"body": {"text": "fixed"}}))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["body"]["text"], "fixed");
    assert!(body["editedAt"].is_string());

    let (status, body) = api.patch(BOB, &id, json!({"resolved": true})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["resolution"]["resolvedBy"], "bob");
    assert!(body["resolution"]["resolvedAt"].is_string());

    let (status, body) = api.patch(CAROL, &id, json!({"resolved": false})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.get("resolution").is_none());
}

#[tokio::test]
async fn the_author_or_a_manager_deletes() {
    let api = api().await;
    let by_carol = api.create(CAROL, "mine").await;
    let by_bob = api.create(BOB, "his").await;
    let path = |id: &str| api.path(&format!("/{id}"));

    let (status, _) = api.call(Method::DELETE, &path(&by_carol), BOB, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = api.call(Method::DELETE, &path(&by_carol), EVE, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = api
        .call(Method::DELETE, &path(&by_carol), CAROL, None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = api.call(Method::DELETE, &path(&by_bob), ALICE, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = api.call(Method::GET, &path(&by_bob), READER, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_change_feed_names_each_change_without_the_body() {
    let api = api().await;
    let cursor = api.start_cursor().await;
    let id = api.create(CAROL, "secret words").await;
    api.patch(CAROL, &id, json!({"body": {"text": "other secret"}}))
        .await;
    api.patch(BOB, &id, json!({"resolved": true})).await;
    api.patch(BOB, &id, json!({"resolved": false})).await;
    let (status, _) = api
        .call(Method::DELETE, &api.path(&format!("/{id}")), CAROL, None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let changes = api.changes(&cursor).await;
    let kinds: Vec<&str> = changes
        .iter()
        .map(|c| c["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "annotation.created",
            "annotation.updated",
            "annotation.resolved",
            "annotation.reopened",
            "annotation.deleted",
        ]
    );
    for change in &changes {
        assert_eq!(change["fileId"], api.file.id.to_string());
        assert_eq!(change["fields"]["annotation_id"], id.as_str());
        assert_eq!(change["fields"]["anchor_type"], "bbox");
        assert!(!change.to_string().contains("secret"), "{change}");
    }
    // Eve cannot read the file, so its annotation events are not hers to see.
    let path = format!("/v1/changes?cursor={cursor}");
    let (status, body) = api.call(Method::GET, &path, EVE, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changes"], json!([]));
}
