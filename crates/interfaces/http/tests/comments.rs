//! Comments over HTTP (`/v1/files/{fileId}/comments`), over the in-memory fakes: threads and
//! replies, page tokens and the `resolved` filter, edit, resolve, delete with a tombstone, the
//! `invalid_mention` problem, and `comment.*` changes without bodies.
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
use rustdrive_domain::{Access, Node};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const ALICE: &str = "alice-token";
const BOB: &str = "bob-token";
const VIC: &str = "vic-token";
const NINA: &str = "nina-token";

/// Alice's `report.txt`; Bob may comment, Vic may read, Nina signed in without access.
struct Api {
    app: axum::Router,
    report: Node,
}

async fn api() -> Api {
    let world = FakeWorld::new();
    let auth = FakeAuthenticator::default();
    for (token, who) in [(ALICE, "alice"), (BOB, "bob"), (VIC, "vic"), (NINA, "nina")] {
        auth.insert(token, world.ctx(who));
        world.join(who).await;
    }
    let (drive, root) = world.personal_drive("alice").await;
    world.authz.grant_drive("bob", drive.id, Access::Comment);
    world.authz.grant_drive("vic", drive.id, Access::Read);
    let report = seed_file(&world, &root, "report.txt", &[b"numbers"], 1024)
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
        report,
    }
}

impl Api {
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
            Some(json) => builder
                .header("content-type", "application/json")
                .body(Body::from(json.to_string())),
            None => builder.body(Body::empty()),
        };
        let res = self.app.clone().oneshot(req.unwrap()).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    fn comments(&self, rest: &str) -> String {
        format!("/v1/files/{}/comments{rest}", self.report.id)
    }

    async fn post(&self, token: &str, body: Value) -> Value {
        let (status, reply) = self
            .call(Method::POST, &self.comments(""), token, Some(body))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
        reply
    }

    async fn list(&self, query: &str) -> Value {
        let path = self.comments(&format!("?{query}"));
        let (status, body) = self.call(Method::GET, &path, VIC, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }
}

fn id(v: &Value) -> &str {
    v["id"].as_str().unwrap()
}

#[tokio::test]
async fn a_thread_with_replies_pages_newest_first_and_filters_by_resolution() {
    let api = api().await;
    let first = api.post(ALICE, json!({"body": "First"})).await;
    let reply = api
        .post(BOB, json!({"body": "Reply", "parentId": id(&first)}))
        .await;
    let nested = api
        .post(ALICE, json!({"body": "Nested", "parentId": id(&reply)}))
        .await;
    assert_eq!(nested["threadId"], first["id"]);
    assert_eq!(nested["parentId"], first["id"]);
    assert!(first.get("parentId").is_none());
    let second = api
        .post(
            ALICE,
            json!({"body": "Here", "anchor": {"type": "bbox", "page": 1, "x": 0.1, "y": 0.2, "w": 0.3, "h": 0.4}}),
        )
        .await;
    assert_eq!(second["anchor"]["type"], "bbox");
    assert_eq!(second["anchor"]["w"], 0.3);

    let page = api.list("pageSize=1").await;
    assert_eq!(page["threads"][0]["root"]["id"], second["id"]);
    let token = page["nextPageToken"].as_str().unwrap();
    let rest = api.list(&format!("pageSize=1&pageToken={token}")).await;
    let thread = &rest["threads"][0];
    assert_eq!(thread["root"]["id"], first["id"]);
    let replies: Vec<&str> = thread["replies"]
        .as_array()
        .unwrap()
        .iter()
        .map(id)
        .collect();
    assert_eq!(replies, [id(&reply), id(&nested)]);
    assert!(rest.get("nextPageToken").is_none());
    // A token only continues the listing that issued it.
    let other_listing = api.comments(&format!("?resolved=true&pageToken={token}"));
    let (status, _) = api.call(Method::GET, &other_listing, VIC, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, resolved) = api
        .call(
            Method::PATCH,
            &api.comments(&format!("/{}", id(&first))),
            BOB,
            Some(json!({"resolved": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{resolved}");
    assert_eq!(resolved["resolution"]["resolvedBy"], "bob");
    let open = api.list("resolved=false").await;
    assert_eq!(open["threads"].as_array().unwrap().len(), 1);
    assert_eq!(open["threads"][0]["root"]["id"], second["id"]);
}

#[tokio::test]
async fn access_rules_answer_404_403_and_the_author_rule() {
    let api = api().await;
    let comment = api.post(BOB, json!({"body": "mine"})).await;
    let path = api.comments(&format!("/{}", id(&comment)));

    let (status, _) = api
        .call(
            Method::POST,
            &api.comments(""),
            VIC,
            Some(json!({"body": "x"})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = api.call(Method::GET, &path, NINA, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = api
        .call(Method::PATCH, &path, ALICE, Some(json!({"body": "edited"})))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "only the author edits");

    let (status, edited) = api
        .call(Method::PATCH, &path, BOB, Some(json!({"body": "edited"})))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(edited["body"], "edited");
    assert!(edited["editedAt"].is_string());
    let (status, _) = api.call(Method::GET, &path, VIC, None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn deleting_a_root_with_replies_shows_it_deleted_without_a_body() {
    let api = api().await;
    let root = api.post(ALICE, json!({"body": "root"})).await;
    for body in ["one", "two"] {
        api.post(BOB, json!({"body": body, "parentId": id(&root)}))
            .await;
    }
    let path = api.comments(&format!("/{}", id(&root)));
    let (status, _) = api.call(Method::DELETE, &path, BOB, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "someone else's comment");
    let (status, _) = api.call(Method::DELETE, &path, ALICE, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let list = api.list("").await;
    let thread = &list["threads"][0];
    assert!(thread["root"].get("body").is_none());
    assert!(thread["root"]["deletedAt"].is_string());
    assert_eq!(thread["replies"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn a_mention_of_a_non_reader_is_422_naming_them_and_stores_nothing() {
    let api = api().await;
    let (status, problem) = api
        .call(
            Method::POST,
            &api.comments(""),
            ALICE,
            Some(json!({"body": "@bob and @nina, see this"})),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(problem["code"], "invalid_mention");
    assert_eq!(problem["users"], json!(["nina"]));
    assert_eq!(api.list("").await["threads"], json!([]));
}

#[tokio::test]
async fn comment_changes_name_the_mentioned_users_and_never_the_body() {
    let api = api().await;
    let (_, start) = api
        .call(Method::GET, "/v1/changes/start-cursor", VIC, None)
        .await;
    let cursor = start["cursor"].as_str().unwrap();
    let comment = api
        .post(ALICE, json!({"body": "Confidential: @vic please check"}))
        .await;

    let (status, feed) = api
        .call(
            Method::GET,
            &format!("/v1/changes?cursor={cursor}"),
            VIC,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{feed}");
    let change = feed["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["kind"] == "comment.created")
        .unwrap();
    assert_eq!(change["fileId"], api.report.id.to_string());
    assert_eq!(change["fields"]["mentions"], json!(["vic"]));
    assert_eq!(change["fields"]["comment_id"].as_str(), Some(id(&comment)));
    assert_eq!(change["fields"]["thread_id"].as_str(), Some(id(&comment)));
    assert!(!feed.to_string().contains("Confidential"));
}
