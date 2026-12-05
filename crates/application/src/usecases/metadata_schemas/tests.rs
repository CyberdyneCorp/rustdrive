//! Schema registration and document validation over the fakes. Tests that judge schemas
//! themselves use the real [`JsonSchemaValidator`]; the rest keep the world's fake.

use std::collections::BTreeSet;
use std::sync::Arc;

use rustdrive_domain::metadata::{MAX_DOC_BYTES, MAX_SCHEMA_BYTES};
use rustdrive_domain::{
    EventKind, MetadataDoc, MetadataEntry, Namespace, NodeId, Scope, SubjectId,
};
use serde_json::{Value, json};

use super::{get_schema, list_schemas, register_schema, validate_document};
use crate::error::{ErrorCode, ProblemExtra};
use crate::fakes::FakeWorld;
use crate::metadata_schemas::JsonSchemaValidator;
use crate::ports::Clock;
use crate::ports::page::PageRequest;
use crate::uow::UnitOfWork;

const CONTRACT: &str = "legal.contract";

fn contract_v1() -> Value {
    json!({
        "type": "object",
        "required": ["status"],
        "properties": {"status": {"enum": ["draft", "signed"]}}
    })
}

/// Version 2 adds `archived` and requires `party`.
fn contract_v2() -> Value {
    json!({
        "type": "object",
        "required": ["status", "party"],
        "properties": {
            "status": {"enum": ["draft", "signed", "archived"]},
            "party": {"type": "string"}
        }
    })
}

/// A world whose validator is the real one.
fn real_world() -> FakeWorld {
    let mut world = FakeWorld::new();
    world.services.schemas = Arc::new(JsonSchemaValidator::new());
    world
}

fn ns(s: &str) -> Namespace {
    Namespace::parse(s).unwrap()
}

fn doc(value: Value) -> MetadataDoc {
    MetadataDoc::parse(value, MAX_DOC_BYTES).unwrap()
}

fn pointers(err: &crate::AppError) -> Vec<String> {
    let Some(ProblemExtra::Violations(found)) = err.extra() else {
        panic!("{err:?}");
    };
    found.iter().map(|v| v.pointer.clone()).collect()
}

async fn stored_versions(world: &FakeWorld) -> usize {
    world.uow.state().await.metadata_schemas.schemas.len()
}

#[tokio::test]
async fn registering_again_creates_the_next_version() {
    let world = FakeWorld::new();
    let admin = world.admin_ctx("root");
    let s = &world.services;
    let v1 = register_schema(s, &admin, CONTRACT, contract_v1())
        .await
        .unwrap();
    let v2 = register_schema(s, &admin, CONTRACT, contract_v2())
        .await
        .unwrap();
    assert_eq!((v1.version, v2.version), (1, 2));
    assert_eq!(v2.created_by, SubjectId::new("root"));
    assert_eq!(v2.schema, contract_v2());

    let latest = get_schema(s, &admin, CONTRACT, None).await.unwrap();
    assert_eq!(latest.version, 2);
    let first = get_schema(s, &admin, CONTRACT, Some(1)).await.unwrap();
    assert_eq!(first.schema, contract_v1());

    let events = world
        .uow
        .events_of(EventKind::MetadataSchemaRegistered)
        .await;
    let payloads: Vec<(Value, Value)> = events
        .iter()
        .map(|e| (e.payload["namespace"].clone(), e.payload["version"].clone()))
        .collect();
    assert_eq!(
        payloads,
        [(json!(CONTRACT), json!(1)), (json!(CONTRACT), json!(2))]
    );
    assert!(events.iter().all(|e| e.audited && e.node.is_none()));
    // The event names the namespace and version, never the schema.
    assert!(events.iter().all(|e| !e.payload.contains_key("schema")));
}

#[tokio::test]
async fn only_admins_with_the_permission_register() {
    let world = FakeWorld::new();
    let s = &world.services;

    let member = world.ctx("alice");
    let err = register_schema(s, &member, CONTRACT, contract_v1())
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InsufficientScope);

    // The admin scope alone is not enough: the permission is the admin role's.
    let mut scoped = world.ctx("alice");
    scoped.scopes = BTreeSet::from([Scope::Read, Scope::Admin]);
    let err = register_schema(s, &scoped, CONTRACT, contract_v1())
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    let denied = world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denied.len(), 1);
    assert_eq!(denied[0].payload["needed"], "drive.admin.metadata_schemas");

    assert_eq!(stored_versions(&world).await, 0);
    let registered = world
        .uow
        .events_of(EventKind::MetadataSchemaRegistered)
        .await;
    assert_eq!(registered.len(), 0);
}

#[tokio::test]
async fn namespaces_are_checked() {
    let world = FakeWorld::new();
    let admin = world.admin_ctx("root");
    let s = &world.services;
    for bad in [
        "legal",
        "legal.contract.v2",
        "Legal.contract",
        "system.labels",
        // Rustdrive's own writes are not the tenant's to constrain.
        "system.audit",
    ] {
        let err = register_schema(s, &admin, bad, contract_v1())
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest, "{bad}");
    }
    assert_eq!(stored_versions(&world).await, 0);
    let err = get_schema(s, &admin, "legal", None).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest);
    // Hook namespaces take schemas: upload hooks are validated like users.
    register_schema(s, &admin, "hook.exif", json!({"type": "object"}))
        .await
        .unwrap();
}

#[tokio::test]
async fn reading_schemas_needs_the_read_scope() {
    let world = FakeWorld::new();
    let s = &world.services;
    let admin = world.admin_ctx("root");
    register_schema(s, &admin, CONTRACT, contract_v1())
        .await
        .unwrap();
    let mut unscoped = world.ctx("alice");
    unscoped.scopes = BTreeSet::from([Scope::Write]);
    let err = list_schemas(s, &unscoped, &PageRequest::first(10))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InsufficientScope);
    let err = get_schema(s, &unscoped, CONTRACT, None).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::InsufficientScope);
}

/// The fake pages namespaces in byte order, as PostgreSQL does with `COLLATE "C"`: `.` < `_` <
/// letters, where a locale collation would ignore the punctuation.
#[tokio::test]
async fn schemas_are_listed_in_namespace_byte_order() {
    let world = FakeWorld::new();
    let s = &world.services;
    let admin = world.admin_ctx("root");
    for namespace in ["ab.c", "a_b.c", "a.z"] {
        register_schema(s, &admin, namespace, json!({}))
            .await
            .unwrap();
    }
    let mut listed = Vec::new();
    let mut page = PageRequest::first(1);
    loop {
        let found = list_schemas(s, &admin, &page).await.unwrap();
        listed.extend(found.items.into_iter().map(|s| s.namespace.to_string()));
        match found.next {
            Some(next) => page = PageRequest::after(next, 1),
            None => break,
        }
    }
    assert_eq!(listed, ["a.z", "a_b.c", "ab.c"]);
}

#[tokio::test]
async fn an_oversize_schema_is_413_and_stores_nothing() {
    let world = real_world();
    let admin = world.admin_ctx("root");
    let big = json!({"description": "x".repeat(MAX_SCHEMA_BYTES)});
    let err = register_schema(&world.services, &admin, CONTRACT, big)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::PayloadTooLarge);
    // Just under the limit is fine.
    let filler = MAX_SCHEMA_BYTES - r#"{"description":""}"#.len();
    let fits = json!({"description": "x".repeat(filler)});
    register_schema(&world.services, &admin, CONTRACT, fits)
        .await
        .unwrap();
    assert_eq!(stored_versions(&world).await, 1);
}

#[tokio::test]
async fn an_invalid_schema_is_422_and_stores_nothing() {
    let world = real_world();
    let admin = world.admin_ctx("root");
    let s = &world.services;
    let cases = [
        (
            json!({"properties": {"status": {"type": "text"}}}),
            "/properties/status/type",
        ),
        (
            json!({"$ref": "https://example.com/contract.json"}),
            "/$ref",
        ),
        (
            json!({"$schema": "http://json-schema.org/draft-07/schema#"}),
            "/$schema",
        ),
    ];
    for (schema, pointer) in cases {
        let err = register_schema(s, &admin, CONTRACT, schema)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::SchemaViolation);
        assert_eq!(pointers(&err), [pointer]);
    }
    assert_eq!(stored_versions(&world).await, 0);
}

#[tokio::test]
async fn listing_returns_the_latest_version_per_namespace_of_the_callers_tenant() {
    let world = FakeWorld::new();
    let admin = world.admin_ctx("root");
    let s = &world.services;
    register_schema(s, &admin, CONTRACT, contract_v1())
        .await
        .unwrap();
    register_schema(s, &admin, CONTRACT, contract_v2())
        .await
        .unwrap();
    register_schema(s, &admin, "ai.summary", json!({"type": "object"}))
        .await
        .unwrap();

    // Any member reads them.
    let member = world.ctx("alice");
    let page = list_schemas(s, &member, &PageRequest::first(1))
        .await
        .unwrap();
    assert_eq!(page.items[0].namespace.as_str(), "ai.summary");
    let rest = PageRequest::after(page.next.unwrap(), 10);
    let page = list_schemas(s, &member, &rest).await.unwrap();
    let listed: Vec<(&str, u32)> = page
        .items
        .iter()
        .map(|s| (s.namespace.as_str(), s.version))
        .collect();
    assert_eq!(listed, [(CONTRACT, 2)]);
    assert!(page.next.is_none());

    let err = get_schema(s, &member, CONTRACT, Some(3)).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let err = get_schema(s, &member, "legal.other", None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);

    let mut outsider = world.admin_ctx("root");
    outsider.tenant = world.other_tenant();
    let page = list_schemas(s, &outsider, &PageRequest::first(10))
        .await
        .unwrap();
    assert_eq!(page.items, []);
    let err = get_schema(s, &outsider, CONTRACT, None).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn writes_are_validated_against_the_latest_version() {
    let world = real_world();
    let admin = world.admin_ctx("root");
    let s = &world.services;
    let tenant = world.tenant();
    let contract = ns(CONTRACT);
    let mut tx = world.uow.begin().await.unwrap();

    // Without a schema anything goes, and no version is recorded.
    let any = doc(json!({"status": "maybe"}));
    let version = validate_document(s, tx.as_mut(), tenant, &contract, &any).await;
    assert_eq!(version.unwrap(), None);
    drop(tx);

    register_schema(s, &admin, CONTRACT, contract_v1())
        .await
        .unwrap();
    let mut tx = world.uow.begin().await.unwrap();
    let signed = doc(json!({"status": "signed"}));
    let version = validate_document(s, tx.as_mut(), tenant, &contract, &signed).await;
    assert_eq!(version.unwrap(), Some(1));

    let err = validate_document(s, tx.as_mut(), tenant, &contract, &any)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::SchemaViolation);
    assert_eq!(pointers(&err), ["/status"]);

    // Other namespaces and tenants are not affected by the schema.
    let summary = ns("ai.summary");
    let version = validate_document(s, tx.as_mut(), tenant, &summary, &any).await;
    assert_eq!(version.unwrap(), None);
    let other = world.other_tenant();
    let version = validate_document(s, tx.as_mut(), other, &contract, &any).await;
    assert_eq!(version.unwrap(), None);
}

/// Task 2.3 at the use-case level: a document written under version 1 keeps it when version 2
/// is registered, and its next write is validated against version 2.
#[tokio::test]
async fn a_new_version_leaves_stored_documents_alone() {
    let world = real_world();
    let admin = world.admin_ctx("root");
    let s = &world.services;
    let tenant = world.tenant();
    let contract = ns(CONTRACT);
    let (_, root) = world.personal_drive("alice").await;
    register_schema(s, &admin, CONTRACT, contract_v1())
        .await
        .unwrap();

    let draft = doc(json!({"status": "draft"}));
    let mut tx = world.uow.begin().await.unwrap();
    let version = validate_document(s, tx.as_mut(), tenant, &contract, &draft)
        .await
        .unwrap();
    let entry = MetadataEntry {
        tenant,
        node: root.id,
        namespace: contract.clone(),
        doc: draft.clone(),
        schema_version: version,
        revision: 1,
        updated_by: SubjectId::new("alice"),
        updated_at: world.clock.now(),
    };
    tx.metadata().put(&entry).await.unwrap();
    tx.commit().await.unwrap();

    register_schema(s, &admin, CONTRACT, contract_v2())
        .await
        .unwrap();
    assert_eq!(
        stored_schema_version(&world, root.id, &contract).await,
        Some(1)
    );

    // The next write is held to version 2: the same document now lacks `party`.
    let mut tx = world.uow.begin().await.unwrap();
    let err = validate_document(s, tx.as_mut(), tenant, &contract, &draft)
        .await
        .unwrap_err();
    assert_eq!(pointers(&err), [""]);
    let archived = doc(json!({"status": "archived", "party": "Acme"}));
    let version = validate_document(s, tx.as_mut(), tenant, &contract, &archived)
        .await
        .unwrap();
    assert_eq!(version, Some(2));
}

async fn stored_schema_version(
    world: &FakeWorld,
    node: NodeId,
    namespace: &Namespace,
) -> Option<u32> {
    let mut tx = world.uow.begin().await.unwrap();
    tx.metadata()
        .get(world.tenant(), node, namespace)
        .await
        .unwrap()
        .unwrap()
        .schema_version
}
