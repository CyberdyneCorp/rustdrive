//! `/v1/files/{fileId}/metadata/{namespace}` (tasks 1.2, 1.3, 1.5): get, put, merge patch and
//! delete through the real router over the in-memory fakes, with `ETag` and `If-Match`, the
//! size limit, schemas, the namespace write rule and the change feed.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::ports::{Clock, IdGen};
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::{RequestContext, UnitOfWork};
use rustdrive_domain::{
    Access, Namespace, NewNode, Node, NodeId, NodeKind, NodeName, Scope, SubjectId,
};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const ALICE: &str = "alice-token";
const VIEWER: &str = "viewer-token";
const EVE: &str = "eve-token";
const READ_SCOPE: &str = "read-scope-token";
const OUTSIDER: &str = "other-tenant-token";

struct Api {
    world: FakeWorld,
    app: axum::Router,
    file: Node,
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

/// Alice's personal drive with `contract.pdf`. Rita may only read it, Eve has no access, and
/// one of Alice's tokens carries the read scope only.
async fn api() -> Api {
    let world = FakeWorld::new();
    let auth = FakeAuthenticator::default();
    auth.insert(ALICE, world.ctx("alice"));
    auth.insert(VIEWER, world.ctx("rita"));
    auth.insert(EVE, world.ctx("eve"));
    let mut read_scope = world.ctx("alice");
    read_scope.scopes.remove(&Scope::Write);
    auth.insert(READ_SCOPE, read_scope);
    let mut outsider: RequestContext = world.ctx("alice");
    outsider.tenant = world.other_tenant();
    auth.insert(OUTSIDER, outsider);

    let (drive, root) = world.personal_drive("alice").await;
    world.authz.grant_drive("rita", drive.id, Access::Read);
    let new = NewNode {
        id: NodeId::from_uuid(world.ids.next()),
        kind: NodeKind::File,
        name: NodeName::parse("contract.pdf").unwrap(),
        created_by: SubjectId::new("alice"),
        at: world.clock.now(),
    };
    let file = Node::child_of(&root, new, world.services.settings.max_depth).unwrap();
    let mut tx = world.uow.begin().await.unwrap();
    tx.tree().insert(&file).await.unwrap();
    tx.commit().await.unwrap();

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
        file,
    }
}

impl Api {
    fn path(&self, namespace: &str) -> String {
        format!("/v1/files/{}/metadata/{namespace}", self.file.id)
    }

    /// Sends `body` with `content_type`, and `headers`.
    async fn send(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<(&str, String)>,
        headers: &[(&str, &str)],
    ) -> Reply {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {token}"));
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let req = match body {
            Some((content_type, b)) => builder
                .header("content-type", content_type)
                .body(Body::from(b)),
            None => builder.body(Body::empty()),
        }
        .unwrap();
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        Reply {
            status,
            headers,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        }
    }

    async fn get(&self, namespace: &str, token: &str) -> Reply {
        self.send(Method::GET, &self.path(namespace), token, None, &[])
            .await
    }

    async fn put(&self, namespace: &str, token: &str, doc: &Value) -> Reply {
        self.put_if(namespace, token, doc, &[]).await
    }

    async fn put_if(
        &self,
        namespace: &str,
        token: &str,
        doc: &Value,
        headers: &[(&str, &str)],
    ) -> Reply {
        let body = Some(("application/json", doc.to_string()));
        self.send(Method::PUT, &self.path(namespace), token, body, headers)
            .await
    }

    async fn patch(&self, token: &str, patch: &Value, headers: &[(&str, &str)]) -> Reply {
        let body = Some(("application/merge-patch+json", patch.to_string()));
        let target = self.path("legal.contract");
        self.send(Method::PATCH, &target, token, body, headers)
            .await
    }

    async fn delete(&self, namespace: &str, token: &str, headers: &[(&str, &str)]) -> Reply {
        self.send(Method::DELETE, &self.path(namespace), token, None, headers)
            .await
    }
}

fn code(reply: &Reply) -> &str {
    reply.body["code"].as_str().unwrap_or_default()
}

fn etag(reply: &Reply) -> String {
    reply.headers["etag"].to_str().unwrap().to_owned()
}

#[tokio::test]
async fn a_document_is_put_and_read_back_with_its_etag() {
    let api = api().await;
    let put = api
        .put("legal.contract", ALICE, &json!({"status": "draft"}))
        .await;
    assert_eq!(put.status, StatusCode::OK, "{}", put.body);
    assert_eq!(put.body["namespace"], "legal.contract");
    assert_eq!(put.body["doc"], json!({"status": "draft"}));
    assert_eq!(put.body["updatedBy"], "alice");
    assert!(put.body.get("schemaVersion").is_none());
    assert_eq!(put.body["etag"], etag(&put), "header and body agree");

    let got = api.get("legal.contract", VIEWER).await;
    assert_eq!(got.status, StatusCode::OK, "{}", got.body);
    assert_eq!(got.body, put.body);
    assert_eq!(etag(&got), etag(&put));

    let again = api
        .put("legal.contract", ALICE, &json!({"status": "draft"}))
        .await;
    assert_ne!(etag(&again), etag(&put), "every write changes the tag");
    let other = api
        .put("ai.summary", ALICE, &json!({"status": "draft"}))
        .await;
    assert_ne!(etag(&other), etag(&put), "tags differ across namespaces");
}

#[tokio::test]
async fn a_conditional_read_answers_304_or_412() {
    let api = api().await;
    let put = api.put("legal.contract", ALICE, &json!({"a": 1})).await;
    let tag = etag(&put);
    let path = api.path("legal.contract");
    let fresh = api
        .send(Method::GET, &path, ALICE, None, &[("if-none-match", &tag)])
        .await;
    assert_eq!(fresh.status, StatusCode::NOT_MODIFIED);
    let stale = api
        .send(
            Method::GET,
            &path,
            ALICE,
            None,
            &[("if-match", "\"other\"")],
        )
        .await;
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
}

#[tokio::test]
async fn a_merge_patch_merges_and_needs_a_json_media_type() {
    let api = api().await;
    api.put(
        "legal.contract",
        ALICE,
        &json!({"status": "draft", "party": "Acme"}),
    )
    .await;
    let patched = api
        .patch(
            ALICE,
            &json!({"status": "signed", "signed_at": "2026-12-01"}),
            &[],
        )
        .await;
    assert_eq!(patched.status, StatusCode::OK, "{}", patched.body);
    assert_eq!(
        patched.body["doc"],
        json!({"status": "signed", "party": "Acme", "signed_at": "2026-12-01"})
    );
    let text = Some(("text/plain", "{}".to_owned()));
    let path = api.path("legal.contract");
    let reply = api.send(Method::PATCH, &path, ALICE, text, &[]).await;
    assert_eq!(reply.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
}

#[tokio::test]
async fn concurrent_patches_with_the_read_etag_let_only_the_first_win() {
    let api = api().await;
    api.put("legal.contract", ALICE, &json!({"status": "draft"}))
        .await;
    let read = etag(&api.get("legal.contract", ALICE).await);
    let first = api
        .patch(ALICE, &json!({"status": "signed"}), &[("if-match", &read)])
        .await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    let second = api
        .patch(ALICE, &json!({"party": "Acme"}), &[("if-match", &read)])
        .await;
    assert_eq!(second.status, StatusCode::PRECONDITION_FAILED);
    assert_eq!(code(&second), "precondition_failed");
    let delete = api
        .delete("legal.contract", ALICE, &[("if-match", &read)])
        .await;
    assert_eq!(delete.status, StatusCode::PRECONDITION_FAILED);
    let current = etag(&first);
    let delete = api
        .delete("legal.contract", ALICE, &[("if-match", &current)])
        .await;
    assert_eq!(delete.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn a_deleted_documents_etag_does_not_match_its_recreation() {
    let api = api().await;
    let old = etag(
        &api.put("legal.contract", ALICE, &json!({"status": "draft"}))
            .await,
    );
    let delete = api.delete("legal.contract", ALICE, &[]).await;
    assert_eq!(delete.status, StatusCode::NO_CONTENT);
    let recreated = api
        .put("legal.contract", ALICE, &json!({"status": "draft"}))
        .await;
    assert_ne!(etag(&recreated), old);
    let stale = api
        .patch(ALICE, &json!({"status": "signed"}), &[("if-match", &old)])
        .await;
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
    let doc = api.get("legal.contract", ALICE).await;
    assert_eq!(doc.body["doc"], json!({"status": "draft"}), "unchanged");
}

#[tokio::test]
async fn if_match_on_a_missing_document_fails_even_with_a_star() {
    let api = api().await;
    for condition in ["*", "\"x\""] {
        let reply = api
            .put_if(
                "legal.contract",
                ALICE,
                &json!({}),
                &[("if-match", condition)],
            )
            .await;
        assert_eq!(reply.status, StatusCode::PRECONDITION_FAILED, "{condition}");
    }
    let reply = api
        .delete("legal.contract", ALICE, &[("if-match", "*")])
        .await;
    assert_eq!(reply.status, StatusCode::PRECONDITION_FAILED);
    let malformed = api
        .put_if("legal.contract", ALICE, &json!({}), &[("if-match", "nope")])
        .await;
    assert_eq!(malformed.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn an_oversize_document_is_413_and_the_previous_one_stays() {
    let api = api().await;
    api.put("legal.contract", ALICE, &json!({"status": "draft"}))
        .await;
    let big = json!({"x": "y".repeat(70 * 1024)});
    let reply = api.put("legal.contract", ALICE, &big).await;
    assert_eq!(
        reply.status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "{}",
        reply.body
    );
    assert_eq!(code(&reply), "payload_too_large");
    let reply = api.patch(ALICE, &big, &[]).await;
    assert_eq!(reply.status, StatusCode::PAYLOAD_TOO_LARGE);
    let got = api.get("legal.contract", ALICE).await;
    assert_eq!(got.body["doc"], json!({"status": "draft"}));
}

#[tokio::test]
async fn malformed_namespaces_and_documents_are_400() {
    let api = api().await;
    let reply = api.put("legal.contract.v2", ALICE, &json!({})).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(code(&reply), "invalid_request");
    let reply = api.put("legal.contract", ALICE, &json!([1])).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    let reply = api.get("Legal.contract", ALICE).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn access_follows_the_node_and_the_namespace_owner() {
    let api = api().await;
    api.put("legal.contract", ALICE, &json!({"status": "draft"}))
        .await;
    // A viewer reads but cannot write; a stranger and another tenant see nothing.
    assert_eq!(
        api.get("legal.contract", VIEWER).await.status,
        StatusCode::OK
    );
    let doc = json!({"status": "signed"});
    let reply = api.put("legal.contract", VIEWER, &doc).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    let reply = api.delete("legal.contract", VIEWER, &[]).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    for token in [EVE, OUTSIDER] {
        assert_eq!(
            api.get("legal.contract", token).await.status,
            StatusCode::NOT_FOUND
        );
        let reply = api.put("legal.contract", token, &doc).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        let reply = api.put("hook.exif", token, &doc).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
    }
    let reply = api.put("legal.contract", READ_SCOPE, &doc).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(code(&reply), "insufficient_scope");
    // Hook and system namespaces are not the user's, even for the drive owner.
    for namespace in ["hook.exif", "system.audit", "system.labels"] {
        let reply = api.put(namespace, ALICE, &doc).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{namespace}");
        let reply = api.delete(namespace, ALICE, &[]).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{namespace}");
    }
    assert_eq!(
        api.get("system.labels", ALICE).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        api.get("legal.contract", VIEWER).await.body["doc"],
        json!({"status": "draft"})
    );
}

#[tokio::test]
async fn a_missing_document_is_404() {
    let api = api().await;
    assert_eq!(
        api.get("ai.summary", ALICE).await.status,
        StatusCode::NOT_FOUND
    );
    let reply = api.delete("ai.summary", ALICE, &[]).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let unknown = format!("/v1/files/{}/metadata/ai.summary", uuid::Uuid::now_v7());
    let reply = api.send(Method::GET, &unknown, ALICE, None, &[]).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_registered_schema_validates_writes_and_records_its_version() {
    let api = api().await;
    let schema = json!({
        "type": "object",
        "required": ["status"],
        "properties": {"status": {"enum": ["draft", "signed"]}}
    });
    let mut tx = api.world.uow.begin().await.unwrap();
    let ns = Namespace::parse("legal.contract").unwrap();
    let (who, at) = (SubjectId::new("root"), api.world.clock.now());
    tx.metadata_schemas()
        .register(api.world.tenant(), &ns, &schema, &who, at)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let ok = api
        .put("legal.contract", ALICE, &json!({"status": "signed"}))
        .await;
    assert_eq!(ok.status, StatusCode::OK, "{}", ok.body);
    assert_eq!(ok.body["schemaVersion"], 1);
    let bad = api
        .put("legal.contract", ALICE, &json!({"status": "maybe"}))
        .await;
    assert_eq!(bad.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", bad.body);
    assert_eq!(code(&bad), "schema_violation");
    assert_eq!(bad.body["violations"][0]["pointer"], "/status");
    let removed = api.patch(ALICE, &json!({"status": null}), &[]).await;
    assert_eq!(
        removed.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "merged result"
    );
}

#[tokio::test]
async fn the_change_feed_names_changed_keys_but_no_values() {
    let api = api().await;
    let cursor = api
        .send(Method::GET, "/v1/changes/start-cursor", ALICE, None, &[])
        .await
        .body["cursor"]
        .as_str()
        .unwrap()
        .to_owned();
    api.put("legal.contract", ALICE, &json!({"status": "draft"}))
        .await;
    api.patch(ALICE, &json!({"status": "signed"}), &[]).await;

    let path = format!("/v1/changes?cursor={cursor}");
    let feed = api.send(Method::GET, &path, VIEWER, None, &[]).await;
    assert_eq!(feed.status, StatusCode::OK, "{}", feed.body);
    let changes: Vec<&Value> = feed.body["changes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["kind"] == "metadata.updated")
        .collect();
    assert_eq!(changes.len(), 2, "{}", feed.body);
    let last = changes[1];
    assert_eq!(last["fileId"], api.file.id.to_string());
    assert_eq!(
        last["fields"],
        json!({"namespace": "legal.contract", "keys": ["status"]})
    );
    assert!(!feed.body.to_string().contains("signed\""), "no values");
}
