//! Search (`GET /v1/files?q=`, tasks 6.4 and 6.7) and the `fields=labels|metadata` expansions
//! (task 1.6, decision C10) over the in-memory fakes.
//!
//! Sharing is decided by `RebacAuthz` over the fake graph that mirrors grants, so these tests
//! run over `TestAuthz::Rebac`.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::tenancy::TenantRouter;
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld, TestAuthz};
use rustdrive_application::usecases::download::testing::seed_file;
use rustdrive_domain::{NewNode, Node, NodeId, NodeKind, NodeName, SubjectId};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const ALICE: &str = "alice-token";
const BOB: &str = "bob-token";

/// Alice's drive with `finance/q4-report.pdf` and `finance/salaries.xlsx`; bob joined the
/// tenant but holds nothing.
struct Api {
    world: FakeWorld,
    app: axum::Router,
    finance: Node,
    report: Node,
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

impl Reply {
    fn code(&self) -> &str {
        self.body["code"].as_str().unwrap_or_default()
    }

    fn names(&self) -> Vec<&str> {
        self.body["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["name"].as_str().unwrap())
            .collect()
    }

    fn etag(&self) -> &str {
        self.headers["etag"].to_str().unwrap()
    }
}

async fn api() -> Api {
    let world = FakeWorld::with_authz(TestAuthz::Rebac);
    let auth = FakeAuthenticator::default();
    auth.insert(ALICE, world.ctx("alice"));
    auth.insert(BOB, world.ctx("bob"));
    for who in ["alice", "bob"] {
        world.join(who).await;
    }
    let (_, root) = world.personal_drive("alice").await;
    let finance = folder(&world, &root, "finance").await;
    world.clock.advance(Duration::from_secs(1));
    let report = seed_file(&world, &finance, "q4-report.pdf", &[b"numbers"], 1024)
        .await
        .node;
    world.clock.advance(Duration::from_secs(1));
    seed_file(&world, &finance, "salaries.xlsx", &[b"secret"], 1024).await;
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
        finance,
        report,
    }
}

async fn folder(world: &FakeWorld, parent: &Node, name: &str) -> Node {
    use rustdrive_application::ports::{Clock, IdGen};
    let new = NewNode {
        id: NodeId::from_uuid(world.ids.next()),
        kind: NodeKind::Folder,
        name: NodeName::parse(name).unwrap(),
        created_by: SubjectId::new("alice"),
        at: world.clock.now(),
    };
    let node = Node::child_of(parent, new, world.services.settings.max_depth).unwrap();
    let mut tx = rustdrive_application::UnitOfWork::begin(&*world.uow)
        .await
        .unwrap();
    tx.tree().insert(&node).await.unwrap();
    tx.commit().await.unwrap();
    node
}

/// `q` with its spaces, quotes and operators percent-encoded.
fn search(q: &str) -> String {
    let mut out = String::from("/v1/files?q=");
    for b in q.bytes() {
        if b.is_ascii_alphanumeric() || b"-._".contains(&b) {
            out.push(char::from(b));
        } else {
            write!(out, "%{b:02X}").unwrap();
        }
    }
    out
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
        let headers = res.headers().clone();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        Reply {
            status,
            headers,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        }
    }

    async fn get(&self, bearer: &str, path: &str) -> Reply {
        self.call(Method::GET, path, bearer, None).await
    }

    async fn ok(&self, bearer: &str, path: &str) -> Reply {
        let reply = self.get(bearer, path).await;
        assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.body);
        reply
    }

    async fn share_with_bob(&self, node: &Node) {
        let body = json!({"subject": {"type": "user", "id": "bob"}, "role": "viewer"});
        let path = format!("/v1/files/{}/permissions", node.id);
        let reply = self.call(Method::POST, &path, ALICE, Some(body)).await;
        assert!(reply.status.is_success(), "{}", reply.body);
    }

    async fn label(&self, name: &str, node: &Node) {
        let body = json!({"name": name, "color": "#2e7d32"});
        let created = self
            .call(Method::POST, "/v1/labels", ALICE, Some(body))
            .await;
        assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
        let id = created.body["id"].as_str().unwrap();
        let path = format!("/v1/files/{}/labels/{id}", node.id);
        let attached = self.call(Method::PUT, &path, ALICE, None).await;
        assert_eq!(attached.status, StatusCode::NO_CONTENT, "{}", attached.body);
    }

    async fn label_reads(&self) -> usize {
        self.world
            .uow
            .state()
            .await
            .labels
            .reads
            .load(Ordering::SeqCst)
    }
}

/// Search spec, "Unreadable match is hidden" and "Readable match through a share"; the
/// response carries the page and its token only, never a count.
#[tokio::test]
async fn a_match_is_hidden_until_shared_and_nothing_is_counted() {
    let api = api().await;
    let q = search(r#"name ~ "salaries""#);

    let hidden = api.ok(BOB, &q).await;
    assert_eq!(hidden.names(), Vec::<&str>::new());
    assert_eq!(keys(&hidden.body), ["files"]);

    api.share_with_bob(&api.finance).await;
    let found = api.ok(BOB, &q).await;
    assert_eq!(found.names(), ["salaries.xlsx"]);
    assert_eq!(keys(&found.body), ["files"], "no total, no count");
    let owner = api
        .ok(ALICE, &search(r#"name ~ "q4" OR name ~ "sal""#))
        .await;
    assert_eq!(owner.names(), ["salaries.xlsx", "q4-report.pdf"]);
}

fn keys(body: &Value) -> Vec<&str> {
    body.as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect()
}

/// Search spec, "Syntax error": 400 `invalid_query` with the offset of the unclosed
/// parenthesis.
#[tokio::test]
async fn a_syntax_error_points_at_its_offset() {
    let api = api().await;
    let reply = api
        .get(ALICE, &search(r#"label:finance AND (name ~ "q4""#))
        .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(reply.code(), "invalid_query");
    assert_eq!(reply.body["offset"], 18, "{}", reply.body);
}

/// The page token continues only the query and order that issued it (decision C9).
#[tokio::test]
async fn pages_follow_the_token_bound_to_query_and_order() {
    let api = api().await;
    for i in 0..3 {
        api.world.clock.advance(Duration::from_secs(1));
        seed_file(
            &api.world,
            &api.finance,
            &format!("r{i}.pdf"),
            &[b"x"],
            1024,
        )
        .await;
    }
    let q = search(r#"name ~ ".pdf""#);
    let first = api.ok(ALICE, &format!("{q}&pageSize=2")).await;
    assert_eq!(first.names(), ["r2.pdf", "r1.pdf"]);
    let token = first.body["nextPageToken"].as_str().unwrap().to_owned();
    let second = api
        .ok(ALICE, &format!("{q}&pageSize=2&pageToken={token}"))
        .await;
    assert_eq!(second.names(), ["r0.pdf", "q4-report.pdf"]);
    assert!(second.body.get("nextPageToken").is_none());

    let other_query = format!("{}&pageToken={token}", search(r#"name ~ "r""#));
    let other_order = format!("{q}&orderBy=name&pageToken={token}");
    for path in [other_query, other_order] {
        let reply = api.get(ALICE, &path).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{path}");
        assert_eq!(reply.code(), "invalid_request");
    }

    let by_name = api
        .ok(ALICE, &format!("{q}&orderBy=name&descending=true"))
        .await;
    assert_eq!(
        by_name.names(),
        ["r2.pdf", "r1.pdf", "r0.pdf", "q4-report.pdf"]
    );
    let by_created = api.ok(ALICE, &format!("{q}&orderBy=createdTime")).await;
    assert_eq!(
        by_created.names(),
        ["q4-report.pdf", "r0.pdf", "r1.pdf", "r2.pdf"]
    );
}

/// Labels spec, "attach a label, `GET ?fields=labels` includes `finance`"; the expansion is
/// returned only when named, on get, listing and search, with one read per page.
#[tokio::test]
async fn fields_labels_expands_get_listing_and_search_with_one_read_per_page() {
    let api = api().await;
    api.label("finance", &api.report).await;
    let get = format!("/v1/files/{}", api.report.id);

    let plain = api.ok(ALICE, &get).await;
    assert!(plain.body.get("labels").is_none());
    let star = api.ok(ALICE, &format!("{get}?fields=*")).await;
    assert!(star.body.get("labels").is_none());
    let labelled = api.ok(ALICE, &format!("{get}?fields=id,labels")).await;
    assert_eq!(labelled.body["labels"][0]["name"], "finance");
    assert_eq!(keys(&labelled.body), ["id", "labels"]);

    let listing = format!("/v1/files?parentId={}&fields=name,labels", api.finance.id);
    let searching = format!("{}&fields=name,labels", search(r#"name ~ ".""#));
    for path in [listing, searching] {
        let before = api.label_reads().await;
        let page = api.ok(ALICE, &path).await;
        assert_eq!(api.label_reads().await - before, 1, "{path}");
        let files = page.body["files"].as_array().unwrap();
        assert_eq!(files.len(), 2, "{path}");
        for file in files {
            let names: Vec<&str> = file["labels"]
                .as_array()
                .unwrap()
                .iter()
                .map(|l| l["name"].as_str().unwrap())
                .collect();
            let expected: &[&str] = if file["name"] == "q4-report.pdf" {
                &["finance"]
            } else {
                &[]
            };
            assert_eq!(names, expected, "{path}");
        }
    }
    let found = api.ok(ALICE, &search("label:finance")).await;
    assert_eq!(found.names(), ["q4-report.pdf"]);
}

/// Spec "`fields=metadata` returns all namespaces the caller can read": the stored documents
/// by namespace (never `system.labels`); the response's `ETag` changes with a document while
/// the node's own `etag` does not; an unreadable node stays 404.
#[tokio::test]
async fn fields_metadata_embeds_the_documents_and_their_revisions_in_the_etag() {
    let api = api().await;
    api.label("finance", &api.report).await;
    let doc = format!("/v1/files/{}/metadata/legal.contract", api.report.id);
    let put =
        |status: &'static str| api.call(Method::PUT, &doc, ALICE, Some(json!({"status": status})));
    assert_eq!(put("draft").await.status, StatusCode::OK);
    let get = format!("/v1/files/{}", api.report.id);
    let expanded = format!("{get}?fields=id,etag,metadata");

    let plain = api.ok(ALICE, &get).await;
    assert!(plain.body.get("metadata").is_none());
    let first = api.ok(ALICE, &expanded).await;
    assert_eq!(
        first.body["metadata"],
        json!({"legal.contract": {"status": "draft"}})
    );
    assert_ne!(first.etag(), plain.etag(), "the tag covers the documents");
    assert_eq!(first.body["etag"], plain.body["etag"]);

    assert_eq!(put("signed").await.status, StatusCode::OK);
    let second = api.ok(ALICE, &expanded).await;
    assert_eq!(
        second.body["metadata"]["legal.contract"]["status"],
        "signed"
    );
    assert_eq!(
        second.body["etag"], first.body["etag"],
        "the node did not change"
    );
    assert_ne!(second.etag(), first.etag(), "the document did");
    assert_eq!(api.ok(ALICE, &get).await.etag(), plain.etag());
    let again = api.ok(ALICE, &expanded).await;
    assert_eq!(again.etag(), second.etag(), "stable while nothing changes");

    let both = api
        .ok(ALICE, &format!("{get}?fields=metadata,labels"))
        .await;
    assert_ne!(both.etag(), second.etag(), "labels are folded in too");

    let listing = format!("/v1/files?parentId={}&fields=name,metadata", api.finance.id);
    let page = api.ok(ALICE, &listing).await;
    assert!(
        page.body["files"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f.get("metadata").is_none()),
        "metadata expands a get only"
    );
    let denied = api.get(BOB, &expanded).await;
    assert_eq!(denied.status, StatusCode::NOT_FOUND);
}

/// A node without documents has an empty map.
#[tokio::test]
async fn fields_metadata_of_a_node_without_documents_is_empty() {
    let api = api().await;
    let get = format!("/v1/files/{}?fields=metadata", api.finance.id);
    let reply = api.ok(ALICE, &get).await;
    assert_eq!(reply.body, json!({"metadata": {}}));
}
