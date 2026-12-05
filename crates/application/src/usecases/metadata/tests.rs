//! The metadata use cases over the fakes (tasks 1.2 to 1.5).

use rustdrive_domain::{
    Access, EventKind, HookName, MetadataEntry, MetadataWriter, Namespace, Node, NodeId, SubjectId,
};
use serde_json::{Value, json};

use super::*;
use crate::error::{AppError, ErrorCode, ProblemExtra};
use crate::fakes::FakeWorld;
use crate::ports::Clock;
use crate::ports::tree_repo::ChildQuery;
use crate::uow::UnitOfWork;
use crate::usecases::tree::{self, CopyNode, CreateFolder, UpdateNode};
use crate::usecases::upload::target_from;
use crate::usecases::upload::testing::{provision_keys, upload_bytes, upload_to};
use crate::usecases::versions::{VersionRef, restore_version};

const CONTRACT: &str = "legal.contract";

/// Alice's personal drive with folder `docs` and file `docs/contract.pdf` in it.
struct Fixture {
    world: FakeWorld,
    root: Node,
    folder: Node,
    file: Node,
}

async fn fixture() -> Fixture {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    let (_, root) = world.personal_drive("alice").await;
    let alice = world.ctx("alice");
    let create = CreateFolder {
        parent: root.id,
        name: "docs".into(),
    };
    let folder = tree::create_folder(&world.services, &alice, create)
        .await
        .unwrap();
    let file = upload_bytes(&world, &alice, folder.id, "contract.pdf", b"v1")
        .await
        .node;
    Fixture {
        world,
        root,
        folder,
        file,
    }
}

#[allow(clippy::unnecessary_wraps, reason = "shaped as a write precondition")]
fn any(_: Option<&MetadataEntry>) -> Result<(), AppError> {
    Ok(())
}

fn write(node: NodeId, namespace: &str, change: Change) -> WriteMetadata {
    WriteMetadata {
        node,
        namespace: namespace.into(),
        writer: MetadataWriter::User,
        change,
    }
}

impl Fixture {
    async fn put_as(
        &self,
        who: &str,
        namespace: &str,
        doc: Value,
    ) -> Result<MetadataEntry, AppError> {
        let cmd = write(self.file.id, namespace, Change::Replace(doc));
        write_metadata(&self.world.services, &self.world.ctx(who), cmd, any).await
    }

    async fn put(&self, doc: Value) -> MetadataEntry {
        self.put_as("alice", CONTRACT, doc).await.unwrap()
    }

    async fn patch(&self, patch: Value) -> Result<MetadataEntry, AppError> {
        let cmd = write(self.file.id, CONTRACT, Change::Merge(patch));
        write_metadata(&self.world.services, &self.world.ctx("alice"), cmd, any).await
    }

    async fn get_as(&self, who: &str, namespace: &str) -> Result<MetadataEntry, AppError> {
        get_metadata(
            &self.world.services,
            &self.world.ctx(who),
            self.file.id,
            namespace,
        )
        .await
    }

    /// The stored document of `legal.contract`, read as alice.
    async fn doc(&self) -> Value {
        self.get_as("alice", CONTRACT)
            .await
            .unwrap()
            .doc
            .into_value()
    }

    async fn delete_as(&self, who: &str, namespace: &str) -> Result<(), AppError> {
        let cmd = DeleteMetadata {
            node: self.file.id,
            namespace: namespace.into(),
            writer: MetadataWriter::User,
        };
        delete_metadata(&self.world.services, &self.world.ctx(who), cmd, any).await
    }

    /// Bob may read alice's drive and nothing more.
    fn add_viewer(&self) {
        self.world
            .authz
            .grant_drive("bob", self.file.drive, Access::Read);
    }

    async fn updates(&self) -> Vec<rustdrive_domain::Event> {
        self.world.uow.events_of(EventKind::MetadataUpdated).await
    }
}

// --- 1.2: write, read, merge patch, size limit, If-Match ---

#[tokio::test]
async fn a_document_is_written_and_read_back_with_a_bumped_revision() {
    let f = fixture().await;
    let first = f.put(json!({"status": "draft"})).await;
    assert_eq!(first.schema_version, None);
    assert_eq!(first.updated_by, SubjectId::new("alice"));
    assert_eq!(f.doc().await, json!({"status": "draft"}));

    let second = f.put(json!({"status": "signed"})).await;
    assert_eq!(second.revision, first.revision + 1);
    assert_eq!(f.get_as("alice", CONTRACT).await.unwrap(), second);
}

#[tokio::test]
async fn a_merge_patch_follows_rfc_7396() {
    let f = fixture().await;
    let first = f.put(json!({"status": "draft", "party": "Acme"})).await;
    let merged = f
        .patch(json!({"status": "signed", "signed_at": "2026-12-01"}))
        .await
        .unwrap();
    let expected = json!({"status": "signed", "party": "Acme", "signed_at": "2026-12-01"});
    assert_eq!(merged.doc.clone().into_value(), expected);
    assert_eq!(merged.revision, first.revision + 1);
    f.patch(json!({"party": null})).await.unwrap();
    assert_eq!(
        f.doc().await,
        json!({"status": "signed", "signed_at": "2026-12-01"})
    );
}

#[tokio::test]
async fn a_patch_on_a_missing_document_creates_it() {
    let f = fixture().await;
    let created = f
        .patch(json!({"status": "draft", "x": null}))
        .await
        .unwrap();
    assert!(created.revision >= 1);
    assert_eq!(f.doc().await, json!({"status": "draft"}));
}

#[tokio::test]
async fn documents_that_are_not_objects_are_invalid() {
    let f = fixture().await;
    let err = f.put_as("alice", CONTRACT, json!(["x"])).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest);
    f.put(json!({"status": "draft"})).await;
    let err = f.patch(json!("replace")).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest);
    assert_eq!(f.doc().await, json!({"status": "draft"}));
}

#[tokio::test]
async fn an_oversize_document_is_refused_and_the_old_one_kept() {
    let f = fixture().await;
    f.put(json!({"status": "draft"})).await;
    let big = json!({"x": "y".repeat(70 * 1024)});
    let err = f.put_as("alice", CONTRACT, big.clone()).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::PayloadTooLarge);
    let err = f.patch(big).await.unwrap_err();
    assert_eq!(
        err.code(),
        ErrorCode::PayloadTooLarge,
        "the merged size counts"
    );
    assert_eq!(f.doc().await, json!({"status": "draft"}));
    assert_eq!(f.updates().await.len(), 1, "only the first write");
}

#[tokio::test]
async fn the_configured_size_limit_applies_to_the_merged_document() {
    let mut f = fixture().await;
    f.world.services.settings.metadata.max_doc_bytes = 32;
    f.put(json!({"a": "0123456789"})).await;
    let err = f.patch(json!({"b": "0123456789"})).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::PayloadTooLarge);
}

#[tokio::test]
async fn a_failed_precondition_changes_nothing_and_sees_the_current_document() {
    let f = fixture().await;
    let current = f.put(json!({"status": "draft"})).await;
    let stale = |doc: Option<&MetadataEntry>| match doc {
        Some(e) if e.revision == current.revision + 1 => Ok(()),
        _ => Err(AppError::new(ErrorCode::PreconditionFailed, "stale")),
    };
    let (s, alice) = (&f.world.services, f.world.ctx("alice"));
    let cmd = write(
        f.file.id,
        CONTRACT,
        Change::Merge(json!({"status": "signed"})),
    );
    let err = write_metadata(s, &alice, cmd, stale).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::PreconditionFailed);
    let del = DeleteMetadata {
        node: f.file.id,
        namespace: CONTRACT.into(),
        writer: MetadataWriter::User,
    };
    let err = delete_metadata(s, &alice, del, stale).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::PreconditionFailed);
    assert_eq!(f.get_as("alice", CONTRACT).await.unwrap(), current);

    let fresh = |doc: Option<&MetadataEntry>| match doc {
        Some(e) if e.revision == current.revision => Ok(()),
        _ => Err(AppError::new(ErrorCode::PreconditionFailed, "stale")),
    };
    let cmd = write(
        f.file.id,
        CONTRACT,
        Change::Merge(json!({"status": "signed"})),
    );
    write_metadata(s, &alice, cmd, fresh).await.unwrap();
    // The precondition runs before a missing document's 404.
    let none = |doc: Option<&MetadataEntry>| match doc {
        None => Err(AppError::new(ErrorCode::PreconditionFailed, "absent")),
        Some(_) => Ok(()),
    };
    let del = DeleteMetadata {
        node: f.file.id,
        namespace: "ai.summary".into(),
        writer: MetadataWriter::User,
    };
    let err = delete_metadata(s, &alice, del, none).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::PreconditionFailed);
}

#[tokio::test]
async fn delete_removes_the_document_and_a_missing_one_is_not_found() {
    let f = fixture().await;
    let deleted = f.put(json!({"status": "draft"})).await;
    f.delete_as("alice", CONTRACT).await.unwrap();
    let err = f.get_as("alice", CONTRACT).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let err = f.delete_as("alice", CONTRACT).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    // Written again, it does not repeat the deleted document's revision (its ETag).
    let again = f.put(json!({"status": "draft"})).await;
    assert_ne!(again.revision, deleted.revision);
}

#[tokio::test]
async fn a_recreated_document_fails_a_precondition_on_the_deleted_ones_revision() {
    let f = fixture().await;
    let deleted = f.put(json!({"status": "draft"})).await;
    f.delete_as("alice", CONTRACT).await.unwrap();
    f.put(json!({"status": "other"})).await;
    let stale = |doc: Option<&MetadataEntry>| match doc {
        Some(e) if e.revision == deleted.revision => Ok(()),
        _ => Err(AppError::new(ErrorCode::PreconditionFailed, "stale")),
    };
    let (s, alice) = (&f.world.services, f.world.ctx("alice"));
    let cmd = write(f.file.id, CONTRACT, Change::Merge(json!({"x": 1})));
    let err = write_metadata(s, &alice, cmd, stale).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::PreconditionFailed);
    assert_eq!(f.doc().await, json!({"status": "other"}));
}

#[tokio::test]
async fn every_namespace_of_a_node_is_listed_and_folders_carry_metadata_too() {
    let f = fixture().await;
    f.put(json!({"status": "draft"})).await;
    f.put_as("alice", "ai.summary", json!({"text": "x"}))
        .await
        .unwrap();
    let (s, alice) = (&f.world.services, f.world.ctx("alice"));
    let listed: Vec<String> = list_metadata(s, &alice, f.file.id)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.namespace.to_string())
        .collect();
    assert_eq!(listed, ["ai.summary", "legal.contract"]);

    let cmd = write(
        f.folder.id,
        "team.info",
        Change::Replace(json!({"owner": "ops"})),
    );
    write_metadata(s, &alice, cmd, any).await.unwrap();
    let on_folder = list_metadata(s, &alice, f.folder.id).await.unwrap();
    assert_eq!(on_folder.len(), 1);
    let err = list_metadata(s, &f.world.ctx("mallory"), f.file.id)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn malformed_namespaces_are_invalid() {
    let f = fixture().await;
    for bad in ["legal", "legal.contract.v2", "Legal.contract"] {
        let err = f.put_as("alice", bad, json!({})).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest, "{bad}");
        let err = f.get_as("alice", bad).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest, "{bad}");
    }
}

// --- 1.3: permissions and namespace ownership ---

#[tokio::test]
async fn a_viewer_reads_but_cannot_write_or_delete() {
    let f = fixture().await;
    f.put(json!({"status": "draft"})).await;
    f.add_viewer();
    assert_eq!(
        f.get_as("bob", CONTRACT).await.unwrap().doc.into_value(),
        json!({"status": "draft"})
    );
    let err = f
        .put_as("bob", CONTRACT, json!({"status": "signed"}))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    let err = f.delete_as("bob", CONTRACT).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    assert_eq!(f.doc().await, json!({"status": "draft"}));
    let denials = f.world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denials.len(), 2, "both denials are recorded");
}

#[tokio::test]
async fn a_stranger_gets_not_found_for_every_operation() {
    let f = fixture().await;
    f.put(json!({"status": "draft"})).await;
    let err = f.get_as("mallory", CONTRACT).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let err = f.put_as("mallory", CONTRACT, json!({})).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let err = f
        .put_as("mallory", "hook.exif", json!({}))
        .await
        .unwrap_err();
    assert_eq!(
        err.code(),
        ErrorCode::NotFound,
        "no 403 that reveals the node"
    );
    let err = f.delete_as("mallory", CONTRACT).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn users_cannot_write_hook_or_system_namespaces_but_read_them() {
    let f = fixture().await;
    for namespace in ["hook.exif", "system.audit", "system.labels"] {
        let err = f
            .put_as("alice", namespace, json!({"a": 1}))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden, "{namespace}");
        let err = f.delete_as("alice", namespace).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden, "{namespace}");
    }
    let (s, alice) = (&f.world.services, f.world.ctx("alice"));
    let exif = WriteMetadata {
        writer: MetadataWriter::Hook(HookName::parse("exif").unwrap()),
        ..write(f.file.id, "hook.exif", Change::Replace(json!({"iso": 100})))
    };
    write_metadata(s, &alice, exif.clone(), any).await.unwrap();
    let other = WriteMetadata {
        namespace: "hook.ocr".into(),
        ..exif
    };
    let err = write_metadata(s, &alice, other, any).await.unwrap_err();
    assert_eq!(
        err.code(),
        ErrorCode::Forbidden,
        "a hook writes only its own"
    );
    let system = WriteMetadata {
        writer: MetadataWriter::System,
        ..write(
            f.file.id,
            "system.audit",
            Change::Replace(json!({"ok": true})),
        )
    };
    write_metadata(s, &alice, system, any).await.unwrap();

    f.add_viewer();
    assert_eq!(
        f.get_as("bob", "hook.exif").await.unwrap().doc.into_value(),
        json!({"iso": 100})
    );
    assert!(f.get_as("bob", "system.audit").await.is_ok());
}

#[tokio::test]
async fn system_labels_is_never_a_document() {
    let f = fixture().await;
    let err = f.get_as("alice", "system.labels").await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let (s, alice) = (&f.world.services, f.world.ctx("alice"));
    let system = WriteMetadata {
        writer: MetadataWriter::System,
        ..write(f.file.id, "system.labels", Change::Replace(json!({})))
    };
    let err = write_metadata(s, &alice, system, any).await.unwrap_err();
    assert_eq!(
        err.code(),
        ErrorCode::Forbidden,
        "not even Rustdrive itself"
    );
}

#[tokio::test]
async fn trashed_nodes_keep_their_documents_read_only() {
    let f = fixture().await;
    f.put(json!({"status": "draft"})).await;
    let alice = f.world.ctx("alice");
    tree::trash_node(&f.world.services, &alice, f.file.id)
        .await
        .unwrap();
    assert_eq!(f.doc().await, json!({"status": "draft"}));
    let err = f.patch(json!({"status": "signed"})).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
    let err = f.delete_as("alice", CONTRACT).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
}

#[tokio::test]
async fn a_quarantined_nodes_documents_are_not_found() {
    let f = fixture().await;
    f.put(json!({"status": "draft"})).await;
    let mut tx = f.world.uow.begin().await.unwrap();
    tx.tree()
        .quarantine(f.world.tenant(), f.file.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let err = f.get_as("alice", CONTRACT).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let err = f.patch(json!({"status": "signed"})).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn read_scope_alone_cannot_write() {
    let f = fixture().await;
    let mut reader = f.world.ctx("alice");
    reader.scopes = [rustdrive_domain::Scope::Read].into();
    let cmd = write(f.file.id, CONTRACT, Change::Replace(json!({})));
    let err = write_metadata(&f.world.services, &reader, cmd, any)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InsufficientScope);
}

// --- Schemas: the whole new document is validated against the latest version ---

async fn register(f: &Fixture, schema: Value) -> u32 {
    let mut tx = f.world.uow.begin().await.unwrap();
    let ns = Namespace::parse(CONTRACT).unwrap();
    let who = SubjectId::new("root");
    let at = f.world.clock.now();
    let registered = tx
        .metadata_schemas()
        .register(f.world.tenant(), &ns, &schema, &who, at)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    registered.version
}

fn contract_schema() -> Value {
    json!({
        "type": "object",
        "required": ["status"],
        "properties": {"status": {"enum": ["draft", "signed"]}, "value": {"type": "number"}}
    })
}

#[tokio::test]
async fn a_schema_backed_write_records_the_version_or_names_each_violation() {
    let f = fixture().await;
    register(&f, json!({"type": "object"})).await;
    let version = register(&f, contract_schema()).await;
    assert_eq!(version, 2);
    let stored = f.put(json!({"status": "signed"})).await;
    assert_eq!(stored.schema_version, Some(2), "the latest version");

    let err = f
        .put_as("alice", CONTRACT, json!({"status": "maybe"}))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::SchemaViolation);
    let Some(ProblemExtra::Violations(found)) = err.extra() else {
        panic!("{err:?}");
    };
    assert_eq!(found[0].pointer, "/status");
    assert_eq!(f.doc().await, json!({"status": "signed"}));
}

#[tokio::test]
async fn a_merge_patch_is_validated_as_merged_not_as_the_patch() {
    let f = fixture().await;
    register(&f, contract_schema()).await;
    f.put(json!({"status": "draft"})).await;
    // The patch alone lacks the required `status`; the merged document has it.
    let merged = f.patch(json!({"value": 12})).await.unwrap();
    assert_eq!(merged.schema_version, Some(1));
    // The patch alone is valid; removing `status` makes the merged document invalid.
    let err = f.patch(json!({"status": null})).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::SchemaViolation);
    assert_eq!(f.doc().await, json!({"status": "draft", "value": 12}));
}

#[tokio::test]
async fn a_new_schema_version_leaves_existing_documents_alone() {
    let f = fixture().await;
    register(&f, contract_schema()).await;
    f.put(json!({"status": "draft"})).await;
    register(&f, json!({"type": "object", "required": ["owner"]})).await;
    let stored = f.get_as("alice", CONTRACT).await.unwrap();
    assert_eq!(stored.schema_version, Some(1));
}

// --- 1.5: metadata.updated names the changed keys, never values ---

#[tokio::test]
async fn every_write_and_delete_records_the_changed_keys_without_values() {
    let f = fixture().await;
    f.put(json!({"status": "draft", "party": "Acme"})).await;
    f.patch(json!({"status": "signed", "signed_at": "2026-12-01"}))
        .await
        .unwrap();
    f.delete_as("alice", CONTRACT).await.unwrap();

    let events = f.updates().await;
    let keys: Vec<&Value> = events.iter().map(|e| &e.payload["keys"]).collect();
    assert_eq!(
        keys,
        [
            &json!(["party", "status"]),
            &json!(["signed_at", "status"]),
            &json!(["party", "signed_at", "status"]),
        ]
    );
    for event in &events {
        assert_eq!(event.node, Some(f.file.id));
        assert_eq!(event.drive, Some(f.file.drive));
        assert_eq!(event.actor, Some(SubjectId::new("alice")));
        assert_eq!(event.payload["namespace"], CONTRACT);
        assert_eq!(event.payload.len(), 2, "namespace and keys only");
        assert!(!event.audited);
        let text = Value::Object(event.payload.clone()).to_string();
        for value in [r#""draft""#, r#""signed""#, "Acme", "2026-12-01"] {
            assert!(!text.contains(value), "{value} leaked into {text}");
        }
    }
}

#[tokio::test]
async fn a_failed_write_records_no_event() {
    let f = fixture().await;
    let f_world = &f.world;
    f_world.uow.fail_next_commit();
    assert!(f.patch(json!({"status": "draft"})).await.is_err());
    assert_eq!(f.updates().await.len(), 0);
    let err = f.get_as("alice", CONTRACT).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

// --- 1.4: metadata belongs to the node ---

#[tokio::test]
async fn metadata_survives_versions_restores_renames_and_moves() {
    let f = fixture().await;
    let (s, alice) = (&f.world.services, f.world.ctx("alice"));
    let stored = f.put(json!({"status": "signed"})).await;

    let target = target_from(None, None, Some(f.file.id)).unwrap();
    let v2 = upload_to(&f.world, &alice, target, b"v2").await;
    assert_eq!(
        f.get_as("alice", CONTRACT).await.unwrap(),
        stored,
        "new version"
    );

    let first = VersionRef {
        file: f.file.id,
        version: f.file.current_version.unwrap(),
    };
    assert_ne!(first.version, v2.version.id);
    restore_version(s, &alice, first).await.unwrap();
    assert_eq!(
        f.get_as("alice", CONTRACT).await.unwrap(),
        stored,
        "restore"
    );

    let rename = UpdateNode {
        name: Some("signed.pdf".into()),
        ..UpdateNode::new(f.file.id)
    };
    tree::update_node(s, &alice, rename, |_| Ok(()))
        .await
        .unwrap();
    assert_eq!(f.get_as("alice", CONTRACT).await.unwrap(), stored, "rename");

    let mv = UpdateNode {
        parent: Some(f.root.id),
        ..UpdateNode::new(f.file.id)
    };
    tree::update_node(s, &alice, mv, |_| Ok(())).await.unwrap();
    assert_eq!(f.get_as("alice", CONTRACT).await.unwrap(), stored, "move");
    assert_eq!(
        f.updates().await.len(),
        1,
        "none of these is a metadata change"
    );
}

#[tokio::test]
async fn a_copy_carries_the_documents_of_every_copied_node() {
    let f = fixture().await;
    let (s, alice) = (&f.world.services, f.world.ctx("alice"));
    f.put(json!({"status": "signed"})).await;
    let source_revision = f.put(json!({"status": "signed"})).await.revision;
    let cmd = write(
        f.folder.id,
        "team.info",
        Change::Replace(json!({"owner": "ops"})),
    );
    write_metadata(s, &alice, cmd, any).await.unwrap();

    let copy = CopyNode {
        source: f.folder.id,
        parent: Some(f.root.id),
        name: Some("docs copy".into()),
    };
    let folder_copy = tree::copy_node(s, &alice, copy).await.unwrap().node;
    let copied = get_metadata(s, &alice, folder_copy.id, "team.info")
        .await
        .unwrap();
    assert_eq!(copied.doc.into_value(), json!({"owner": "ops"}));
    let children = tree::list_children(
        s,
        &alice,
        tree::ListChildren {
            parent: folder_copy.id,
            query: ChildQuery::default(),
            page: crate::ports::page::PageRequest::first(10),
        },
    )
    .await
    .unwrap();
    let file_copy = &children.items[0].node;
    let doc = get_metadata(s, &alice, file_copy.id, CONTRACT)
        .await
        .unwrap();
    assert_eq!(doc.doc.into_value(), json!({"status": "signed"}));
    assert_eq!(doc.revision, 1, "a copy starts over");
    // The source keeps its own document and revision.
    assert_eq!(
        f.get_as("alice", CONTRACT).await.unwrap().revision,
        source_revision
    );
}
