//! `/v1/metadata-schemas` against the fakes with the real `jsonschema` validator: registration
//! (admin-only, versioned), reads by any member, and the 413/422 answers for bad schemas.
//!
//! The tests that write documents through `PUT`/`PATCH /v1/files/{id}/metadata/{namespace}`
//! (tasks 2.2 and 2.3 over HTTP) need W2-METADATA's routes and are ignored until it merges.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::metadata_schemas::JsonSchemaValidator;
use rustdrive_application::usecases::tree::{CreateFolder, create_folder};
use rustdrive_domain::metadata::MAX_SCHEMA_BYTES;
use rustdrive_domain::{EventKind, Scope};
use rustdrive_http::{ApiState, AppState, PageTokens, router_with_page_tokens};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const ADMIN: &str = "admin-token";
/// Admin scope, but not the `drive.admin.metadata_schemas` permission.
const SCOPED_MEMBER: &str = "scoped-member-token";
const ALICE: &str = "alice-token";

const PATH: &str = "/v1/metadata-schemas";

fn world() -> FakeWorld {
    let mut world = FakeWorld::new();
    world.services.schemas = Arc::new(JsonSchemaValidator::new());
    world
}

fn app(world: &FakeWorld) -> axum::Router {
    let auth = FakeAuthenticator::default();
    auth.insert(ADMIN, world.admin_ctx("root"));
    let mut scoped = world.ctx("bob");
    scoped.scopes = BTreeSet::from([Scope::Read, Scope::Admin]);
    auth.insert(SCOPED_MEMBER, scoped);
    auth.insert(ALICE, world.ctx("alice"));
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        services: Arc::new(world.services.clone()),
    };
    // A fresh router per request: page tokens must verify across them, as across api nodes.
    router_with_page_tokens(health, state, PageTokens::new(b"metadata-schemas-test-key"))
}

async fn send(
    world: &FakeWorld,
    method: Method,
    path: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let content_type = if method == Method::PATCH {
        "application/merge-patch+json"
    } else {
        "application/json"
    };
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"));
    let body = match body {
        Some(json) => {
            req = req.header("content-type", content_type);
            Body::from(json.to_string())
        }
        None => Body::empty(),
    };
    let res = app(world).oneshot(req.body(body).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn register(
    world: &FakeWorld,
    token: &str,
    namespace: &str,
    schema: Value,
) -> (StatusCode, Value) {
    let body = json!({"namespace": namespace, "schema": schema});
    send(world, Method::POST, PATH, token, Some(body)).await
}

/// The contract schema of the spec: `status` is required and one of `draft` and `signed`.
fn contract_v1() -> Value {
    json!({
        "type": "object",
        "required": ["status"],
        "properties": {"status": {"enum": ["draft", "signed"]}}
    })
}

fn contract_v2() -> Value {
    json!({
        "type": "object",
        "required": ["status"],
        "properties": {"status": {"enum": ["draft", "signed", "archived"]}}
    })
}

fn pointers(body: &Value) -> Vec<&str> {
    body["violations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["pointer"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn re_registering_creates_a_new_version() {
    let world = world();
    let (status, v1) = register(&world, ADMIN, "legal.contract", contract_v1()).await;
    assert_eq!(status, StatusCode::CREATED, "{v1}");
    assert_eq!(v1["namespace"], "legal.contract");
    assert_eq!(v1["version"], 1);
    assert_eq!(v1["schema"], contract_v1());
    assert_eq!(v1["createdBy"], "root");
    assert!(v1["createdAt"].is_string());

    let (status, v2) = register(&world, ADMIN, "legal.contract", contract_v2()).await;
    assert_eq!(status, StatusCode::CREATED, "{v2}");
    assert_eq!(v2["version"], 2);

    let (status, latest) = send(
        &world,
        Method::GET,
        &format!("{PATH}/legal.contract"),
        ALICE,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{latest}");
    assert_eq!(latest, v2);
    let path = format!("{PATH}/legal.contract?version=1");
    let (status, first) = send(&world, Method::GET, &path, ALICE, None).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first, v1);

    let registered = world
        .uow
        .events_of(EventKind::MetadataSchemaRegistered)
        .await;
    assert_eq!(registered.len(), 2);
}

#[tokio::test]
async fn members_cannot_register_schemas() {
    let world = world();
    let (status, body) = register(&world, ALICE, "legal.contract", contract_v1()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "insufficient_scope");
    let (status, body) = register(&world, SCOPED_MEMBER, "legal.contract", contract_v1()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "forbidden");

    let (status, body) = send(
        &world,
        Method::GET,
        &format!("{PATH}/legal.contract"),
        ALICE,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn any_member_lists_the_latest_version_per_namespace() {
    let world = world();
    for (namespace, schema) in [
        ("legal.contract", contract_v1()),
        ("legal.contract", contract_v2()),
        ("ai.summary", json!({"type": "object"})),
        ("hook.exif", json!({"type": "object"})),
    ] {
        let (status, body) = register(&world, ADMIN, namespace, schema).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }
    let (status, page) = send(
        &world,
        Method::GET,
        &format!("{PATH}?pageSize=2"),
        ALICE,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let names: Vec<&str> = page["schemas"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["namespace"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["ai.summary", "hook.exif"]);
    let token = page["nextPageToken"].as_str().unwrap();
    let path = format!("{PATH}?pageSize=2&pageToken={token}");
    let (status, page) = send(&world, Method::GET, &path, ALICE, None).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["schemas"][0]["namespace"], "legal.contract");
    assert_eq!(page["schemas"][0]["version"], 2);
    assert!(page.get("nextPageToken").is_none());
}

#[tokio::test]
async fn an_invalid_schema_is_422_with_pointers_into_it() {
    let world = world();
    let cases = [
        (
            json!({"properties": {"status": {"type": "text"}}}),
            "/properties/status/type",
        ),
        (
            json!({"$ref": "https://169.254.169.254/latest/meta-data"}),
            "/$ref",
        ),
        (
            json!({"$schema": "http://json-schema.org/draft-07/schema#"}),
            "/$schema",
        ),
    ];
    for (schema, pointer) in cases {
        let (status, body) = register(&world, ADMIN, "legal.contract", schema).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["code"], "schema_violation");
        assert_eq!(pointers(&body), [pointer]);
    }
    let (status, _) = send(
        &world,
        Method::GET,
        &format!("{PATH}/legal.contract"),
        ADMIN,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn bad_namespaces_and_oversize_schemas_are_refused() {
    let world = world();
    for namespace in [
        "legal",
        "legal.contract.v2",
        "system.labels",
        "system.audit",
    ] {
        let (status, body) = register(&world, ADMIN, namespace, contract_v1()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{namespace}: {body}");
    }
    let (status, _) = send(&world, Method::GET, &format!("{PATH}/Legal"), ALICE, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let big = json!({"description": "x".repeat(MAX_SCHEMA_BYTES)});
    let (status, body) = register(&world, ADMIN, "legal.contract", big).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
    assert_eq!(body["code"], "payload_too_large");
}

/// Alice's folder, which the metadata tests write documents on.
async fn alice_folder(world: &FakeWorld) -> Uuid {
    let (_, root) = world.personal_drive("alice").await;
    let cmd = CreateFolder {
        parent: root.id,
        name: "contracts".into(),
    };
    create_folder(&world.services, &world.ctx("alice"), cmd)
        .await
        .unwrap()
        .id
        .as_uuid()
}

fn metadata_path(node: Uuid) -> String {
    format!("/v1/files/{node}/metadata/legal.contract")
}

/// Task 2.2 over HTTP: a valid document records the schema version, an invalid one is 422
/// naming `/status` and leaves the stored document alone.
#[tokio::test]
#[ignore = "needs W2-METADATA"]
async fn writes_are_validated_against_the_latest_schema() {
    let world = world();
    let node = alice_folder(&world).await;
    let (status, _) = register(&world, ADMIN, "legal.contract", contract_v1()).await;
    assert_eq!(status, StatusCode::CREATED);
    let path = metadata_path(node);

    let signed = json!({"status": "signed"});
    let (status, body) = send(&world, Method::PUT, &path, ALICE, Some(signed.clone())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["schemaVersion"], 1);

    let (status, body) = send(
        &world,
        Method::PUT,
        &path,
        ALICE,
        Some(json!({"status": "maybe"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "schema_violation");
    assert_eq!(pointers(&body), ["/status"]);

    let (status, body) = send(&world, Method::GET, &path, ALICE, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["doc"], signed);
}

/// A merge patch is validated as the merged document: removing a required member is 422.
#[tokio::test]
#[ignore = "needs W2-METADATA"]
async fn a_merge_patch_is_validated_as_the_merged_document() {
    let world = world();
    let node = alice_folder(&world).await;
    register(&world, ADMIN, "legal.contract", contract_v1()).await;
    let path = metadata_path(node);
    let (status, _) = send(
        &world,
        Method::PUT,
        &path,
        ALICE,
        Some(json!({"status": "draft"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // The patch alone would break `required`; the merged document does not.
    let (status, body) = send(
        &world,
        Method::PATCH,
        &path,
        ALICE,
        Some(json!({"party": "Acme"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = send(
        &world,
        Method::PATCH,
        &path,
        ALICE,
        Some(json!({"status": null})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(pointers(&body), [""]);
}

/// Task 2.3 over HTTP: registering v2 leaves a document written under v1 at version 1 until
/// it is next written.
#[tokio::test]
#[ignore = "needs W2-METADATA"]
async fn documents_keep_their_schema_version_until_written_again() {
    let world = world();
    let node = alice_folder(&world).await;
    register(&world, ADMIN, "legal.contract", contract_v1()).await;
    let path = metadata_path(node);
    let (status, _) = send(
        &world,
        Method::PUT,
        &path,
        ALICE,
        Some(json!({"status": "signed"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = register(&world, ADMIN, "legal.contract", contract_v2()).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, body) = send(&world, Method::GET, &path, ALICE, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["schemaVersion"], 1);

    let archived = json!({"status": "archived"});
    let (status, body) = send(&world, Method::PUT, &path, ALICE, Some(archived)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["schemaVersion"], 2);
}
