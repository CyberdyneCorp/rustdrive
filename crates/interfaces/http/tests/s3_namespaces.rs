//! The S3 metadata namespaces through the REST API (phase-4a task 2.6, decision C11 of D-4a.6):
//! `s3.tags` and `s3.meta` are written by the S3 gateway only, so
//! `GET /v1/files/{id}/metadata/{namespace}` returns them and `PUT`, `PATCH` and `DELETE` are
//! 403, leaving them unchanged.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::UnitOfWork;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::ports::{Clock, IdGen};
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::usecases::metadata::{Change, WriteMetadata, write_metadata};
use rustdrive_domain::{
    MetadataWriter, NewNode, Node, NodeId, NodeKind, NodeName, Protocol, SubjectId,
};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const ALICE: &str = "alice-token";

struct Api {
    app: axum::Router,
    file: Node,
}

/// Alice's `a.txt`, whose `s3.tags` and `s3.meta` the S3 gateway wrote.
async fn api() -> Api {
    let world = FakeWorld::new();
    let auth = FakeAuthenticator::default();
    auth.insert(ALICE, world.ctx("alice"));
    let (_, root) = world.personal_drive("alice").await;
    let new = NewNode {
        id: NodeId::from_uuid(world.ids.next()),
        kind: NodeKind::File,
        name: NodeName::parse("a.txt").unwrap(),
        created_by: SubjectId::new("alice"),
        at: world.clock.now(),
    };
    let file = Node::child_of(&root, new, world.services.settings.max_depth).unwrap();
    let mut tx = world.uow.begin().await.unwrap();
    tx.tree().insert(&file).await.unwrap();
    tx.commit().await.unwrap();
    for (namespace, doc) in [
        ("s3.tags", json!({"team": "red"})),
        ("s3.meta", json!({"colour": "blue"})),
    ] {
        let cmd = WriteMetadata {
            node: file.id,
            namespace: namespace.into(),
            writer: MetadataWriter::Protocol(Protocol::S3),
            change: Change::Replace(doc),
        };
        write_metadata(&world.services, &world.ctx("alice"), cmd, |_| Ok(()))
            .await
            .unwrap();
    }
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

impl Api {
    async fn send(
        &self,
        method: Method,
        namespace: &str,
        body: Option<(&str, Value)>,
    ) -> (StatusCode, Value) {
        let builder = Request::builder()
            .method(method)
            .uri(format!("/v1/files/{}/metadata/{namespace}", self.file.id))
            .header("authorization", format!("Bearer {ALICE}"));
        let req = match body {
            Some((content_type, doc)) => builder
                .header("content-type", content_type)
                .body(Body::from(doc.to_string())),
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
}

#[tokio::test]
async fn rest_reads_the_s3_namespaces_but_cannot_change_them() {
    let api = api().await;
    for (namespace, stored) in [
        ("s3.tags", json!({"team": "red"})),
        ("s3.meta", json!({"colour": "blue"})),
    ] {
        let (status, body) = api.send(Method::GET, namespace, None).await;
        assert_eq!(status, StatusCode::OK, "{namespace}: {body}");
        assert_eq!(body["doc"], stored, "{namespace}");

        let doc = json!({"team": "blue"});
        let changes = [
            (Method::PUT, Some(("application/json", doc.clone()))),
            (Method::PATCH, Some(("application/merge-patch+json", doc))),
            (Method::DELETE, None),
        ];
        for (method, body) in changes {
            let (status, reply) = api.send(method.clone(), namespace, body).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{method} {namespace}: {reply}"
            );
        }

        let (_, body) = api.send(Method::GET, namespace, None).await;
        assert_eq!(body["doc"], stored, "{namespace} is unchanged");
    }
}
