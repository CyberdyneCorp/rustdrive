//! S3 bucket aliases over HTTP (`/v1/admin/bucket-aliases`, task 2.2, decisions C6 and C16 of
//! D-4a.6), over the in-memory fakes: admins create, page and delete them; members are 403 and
//! audited; drive slugs, `personal` and taken names are 409; unreadable folders 404.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::tenancy::TenantRouter;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::ports::{Clock, IdGen};
use rustdrive_application::{RequestContext, UnitOfWork};
use rustdrive_domain::{EventKind, NewNode, Node, NodeId, NodeKind, NodeName, Scope, SubjectId};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const ADMIN: &str = "admin-token";
const MEMBER: &str = "member-token";

struct Api {
    world: FakeWorld,
    app: axum::Router,
    folder: Node,
    unreadable: Node,
}

async fn folder(world: &FakeWorld, parent: &Node, name: &str) -> Node {
    let new = NewNode {
        id: NodeId::from_uuid(world.ids.next()),
        kind: NodeKind::Folder,
        name: NodeName::parse(name).unwrap(),
        created_by: SubjectId::new("root"),
        at: world.clock.now(),
    };
    let node = Node::child_of(parent, new, world.services.settings.max_depth).unwrap();
    let mut tx = world.uow.begin().await.unwrap();
    tx.tree().insert(&node).await.unwrap();
    tx.commit().await.unwrap();
    node
}

async fn api() -> Api {
    let world = FakeWorld::new();
    let auth = FakeAuthenticator::default();
    auth.insert(ADMIN, world.admin_ctx("root"));
    auth.insert(
        MEMBER,
        RequestContext {
            scopes: Scope::ALL.into_iter().collect(),
            ..world.ctx("alice")
        },
    );
    let (_, finance) = world.shared_drive("Finance", "root").await;
    let invoices = folder(&world, &finance, "Invoices").await;
    let (_, bobs) = world.personal_drive("bob").await;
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
        world,
        folder: invoices,
        unreadable: bobs,
    }
}

impl Api {
    async fn call(
        &self,
        method: Method,
        path: &str,
        bearer: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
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
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn create(&self, bearer: &str, name: &str, folder: &Node) -> (StatusCode, Value) {
        let body = json!({"name": name, "folderId": folder.id.to_string()});
        self.call(Method::POST, "/v1/admin/bucket-aliases", bearer, Some(body))
            .await
    }

    async fn names(&self, query: &str) -> (Vec<String>, Option<String>) {
        let path = format!("/v1/admin/bucket-aliases{query}");
        let (status, body) = self.call(Method::GET, &path, ADMIN, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let names = body["aliases"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["name"].as_str().unwrap().to_owned())
            .collect();
        (names, body["nextPageToken"].as_str().map(str::to_owned))
    }
}

#[tokio::test]
async fn an_admin_creates_pages_and_deletes_aliases() {
    let api = api().await;
    let (status, body) = api.create(ADMIN, "invoices", &api.folder).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["name"], "invoices");
    assert_eq!(body["folderId"], api.folder.id.to_string());
    assert_eq!(body["createdBy"], "root");
    assert!(body["createdAt"].is_string());
    for name in ["bills", "receipts"] {
        let (status, _) = api.create(ADMIN, name, &api.folder).await;
        assert_eq!(status, StatusCode::CREATED);
    }

    let (first, next) = api.names("?pageSize=2").await;
    assert_eq!(first, ["bills", "invoices"]);
    let (rest, next) = api
        .names(&format!("?pageSize=2&pageToken={}", next.unwrap()))
        .await;
    assert_eq!((rest, next), (vec!["receipts".to_owned()], None));

    let path = "/v1/admin/bucket-aliases/invoices";
    let (status, _) = api.call(Method::DELETE, path, ADMIN, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = api.call(Method::DELETE, path, ADMIN, None).await;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("not_found"))
    );
    let created = api.world.uow.events_of(EventKind::BucketAliasCreated).await;
    let deleted = api.world.uow.events_of(EventKind::BucketAliasDeleted).await;
    assert_eq!((created.len(), deleted.len()), (3, 1));
}

#[tokio::test]
async fn taken_names_are_409_and_bad_targets_404_or_400() {
    let api = api().await;
    api.create(ADMIN, "invoices", &api.folder).await;
    for name in ["invoices", "finance", "personal"] {
        let (status, body) = api.create(ADMIN, name, &api.folder).await;
        assert_eq!(status, StatusCode::CONFLICT, "{name}: {body}");
        assert_eq!(body["code"], "name_conflict");
    }
    let (status, body) = api.create(ADMIN, "Not_A_Bucket", &api.folder).await;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("invalid_request"))
    );
    let (status, _) = api.create(ADMIN, "bobs", &api.unreadable).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "an unreadable folder");
}

#[tokio::test]
async fn members_are_refused_and_the_refusal_is_audited() {
    let api = api().await;
    let (status, body) = api.create(MEMBER, "invoices", &api.folder).await;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("forbidden"))
    );
    let (status, _) = api
        .call(Method::GET, "/v1/admin/bucket-aliases", MEMBER, None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let denied = api.world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denied.len(), 2);
    let created = api.world.uow.events_of(EventKind::BucketAliasCreated).await;
    assert_eq!(created.len(), 0);
}
