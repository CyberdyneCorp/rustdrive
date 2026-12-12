//! Metadata documents against PostgreSQL (tasks 1.2, 1.4, 1.5): the `metadata` repository
//! under the metadata use cases over `PgAuthz`, with the tree, version and copy use cases
//! around it. The KMS and blob store are the in-memory fakes; no schema is registered (the
//! schema repository is W2-SCHEMAS').
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database, dropped again afterwards.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;

use bytes::Bytes;
use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::content::ContentKeys;
use rustdrive_application::fakes::{
    FakeAuditLog, FakeBlobStore, FakeHooks, FakeKms, FakeSchemaValidator,
};
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::usecases::metadata::{
    Change, DeleteMetadata, WriteMetadata, delete_metadata, get_metadata, list_metadata,
    write_metadata,
};
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::upload::{SimpleUpload, simple_upload};
use rustdrive_application::usecases::versions::{VersionRef, restore_version};
use rustdrive_application::usecases::{drives, tree};
use rustdrive_application::{AppError, ErrorCode, RequestContext, Services, Settings};
use rustdrive_domain::{
    MetadataEntry, MetadataWriter, Node, NodeId, NodeName, OrgId, Role, Scope, SubjectId,
    UploadTarget,
};
use rustdrive_postgres::{Database, DbSettings, PgAuthz, PgRateLimiter, PgUnitOfWork};
use serde_json::{Value, json};
use sqlx::Connection;

const CONTRACT: &str = "legal.contract";

/// A fresh database, dropped again when the test ends (pass or fail).
struct TestDb {
    db: Database,
    admin_url: String,
    name: String,
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let (url, name) = (self.admin_url.clone(), self.name.clone());
        // Drop runs inside the test's runtime, so the cleanup gets a runtime of its own.
        let cleanup = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let mut admin = sqlx::PgConnection::connect(&url).await.unwrap();
                let sql = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
                sqlx::query(sqlx::AssertSqlSafe(sql))
                    .execute(&mut admin)
                    .await
                    .unwrap();
            });
        });
        let _ = cleanup.join();
    }
}

async fn fresh_db() -> Option<TestDb> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
    let name = format!(
        "rd_test_metadata_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    );
    let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
    // `name` is letters, digits and underscores only, so interpolating it is safe.
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut admin)
        .await
        .unwrap();
    let (base, _) = admin_url.rsplit_once('/').unwrap();
    let db = Database::connect_lazy(&DbSettings {
        url: format!("{base}/{name}"),
        max_connections: 8,
    })
    .unwrap();
    db.migrate().await.unwrap();
    Some(TestDb {
        db,
        admin_url,
        name,
    })
}

/// Alice's drive with `root/docs/contract.pdf`.
struct World {
    db: TestDb,
    services: Services,
    alice: RequestContext,
    root: NodeId,
    folder: Node,
    file: Node,
}

async fn world() -> Option<World> {
    let db = fresh_db().await?;
    let kms = Arc::new(FakeKms);
    let services = Services {
        uow: Arc::new(PgUnitOfWork::new(&db.db)),
        authz: Arc::new(PgAuthz::new(&db.db)),
        blobs: Arc::new(FakeBlobStore::default()),
        keys: ContentKeys::new(kms.clone()),
        kms,
        audit: Arc::new(FakeAuditLog::default()),
        hooks: Arc::new(FakeHooks::default()),
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidV7Ids),
        relationships: Relationships::without_graph(Arc::new(PgUnitOfWork::new(&db.db))),
        rate_limiter: Arc::new(PgRateLimiter::new(&db.db)),
        search: Arc::new(rustdrive_postgres::PgSearchIndex::new(&db.db)),
        schemas: Arc::new(FakeSchemaValidator),
        routes: rustdrive_application::tenancy::RoutingKeys::local(),
        settings: Settings::default(),
    };
    let alice = sign_in(&services, "alice").await;
    let root = drives::list_drives(&services, &alice).await.unwrap()[0]
        .drive
        .root;
    let cmd = tree::CreateFolder {
        parent: root,
        name: "docs".into(),
    };
    let folder = tree::create_folder(&services, &alice, cmd).await.unwrap();
    let target = UploadTarget::NewFile {
        parent: folder.id,
        name: NodeName::parse("contract.pdf").unwrap(),
    };
    let file = upload(&services, &alice, target, b"v1").await;
    Some(World {
        db,
        services,
        alice,
        root,
        folder,
        file,
    })
}

async fn sign_in(services: &Services, subject: &str) -> RequestContext {
    let roles = BTreeSet::from([Role::Member]);
    let caller = Caller {
        org: OrgId::new("acme"),
        subject: SubjectId::new(subject),
        roles: roles.clone(),
    };
    let tenant = Provisioner::new(services, KmsKeyId("test-master".into()))
        .resolve(&caller)
        .await
        .unwrap();
    RequestContext {
        install_permissions: std::collections::BTreeSet::new(),
        tenant,
        subject: SubjectId::new(subject),
        permissions: permissions_for(&roles),
        roles,
        scopes: BTreeSet::from([Scope::Read, Scope::Write]),
        request_id: None,
    }
}

async fn upload(s: &Services, ctx: &RequestContext, target: UploadTarget, data: &[u8]) -> Node {
    let cmd = SimpleUpload {
        target,
        mime_type: "application/pdf".into(),
        body: Box::pin(futures::stream::iter([Ok(Bytes::copy_from_slice(data))])),
    };
    simple_upload(s, ctx, cmd).await.unwrap().node
}

#[allow(clippy::unnecessary_wraps, reason = "shaped as a write precondition")]
fn any(_: Option<&MetadataEntry>) -> Result<(), AppError> {
    Ok(())
}

impl World {
    async fn write(&self, node: NodeId, change: Change) -> Result<MetadataEntry, AppError> {
        let cmd = WriteMetadata {
            node,
            namespace: CONTRACT.into(),
            writer: MetadataWriter::User,
            change,
        };
        write_metadata(&self.services, &self.alice, cmd, any).await
    }

    async fn put(&self, doc: Value) -> MetadataEntry {
        self.write(self.file.id, Change::Replace(doc))
            .await
            .unwrap()
    }

    async fn get(&self, node: NodeId) -> Result<MetadataEntry, AppError> {
        get_metadata(&self.services, &self.alice, node, CONTRACT).await
    }

    /// `(namespace, keys)` of every `metadata.updated` row, oldest first.
    async fn updates(&self) -> Vec<(Value, Value)> {
        let rows: Vec<(Value,)> = sqlx::query_as(
            "SELECT payload FROM events WHERE kind = 'metadata.updated' ORDER BY seq",
        )
        .fetch_all(self.db.db.pool())
        .await
        .unwrap();
        rows.into_iter()
            .map(|(p,)| (p["namespace"].clone(), p["keys"].clone()))
            .collect()
    }
}

#[tokio::test]
async fn documents_are_written_patched_listed_and_deleted() {
    let Some(w) = world().await else { return };
    let first = w.put(json!({"status": "draft", "party": "Acme"})).await;
    assert_eq!(first.schema_version, None);
    assert_eq!(w.get(w.file.id).await.unwrap(), first, "round trip");

    let patch = json!({"status": "signed", "party": null, "terms": {"days": 30}});
    let patched = w.write(w.file.id, Change::Merge(patch)).await.unwrap();
    assert_eq!(patched.revision, first.revision + 1);
    let stored = w.get(w.file.id).await.unwrap();
    assert_eq!(
        stored.doc.into_value(),
        json!({"status": "signed", "terms": {"days": 30}})
    );

    let summary = WriteMetadata {
        node: w.file.id,
        namespace: "ai.summary".into(),
        writer: MetadataWriter::User,
        change: Change::Replace(json!({"text": "x"})),
    };
    write_metadata(&w.services, &w.alice, summary, any)
        .await
        .unwrap();
    let listed: Vec<String> = list_metadata(&w.services, &w.alice, w.file.id)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.namespace.to_string())
        .collect();
    assert_eq!(listed, ["ai.summary", CONTRACT]);

    let cmd = DeleteMetadata {
        node: w.file.id,
        namespace: CONTRACT.into(),
        writer: MetadataWriter::User,
    };
    delete_metadata(&w.services, &w.alice, cmd.clone(), any)
        .await
        .unwrap();
    assert_eq!(
        w.get(w.file.id).await.unwrap_err().code(),
        ErrorCode::NotFound
    );
    let err = delete_metadata(&w.services, &w.alice, cmd, any)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);

    assert_eq!(
        w.updates().await,
        [
            (json!(CONTRACT), json!(["party", "status"])),
            (json!(CONTRACT), json!(["party", "status", "terms"])),
            (json!("ai.summary"), json!(["text"])),
            (json!(CONTRACT), json!(["status", "terms"])),
        ]
    );

    let again = w.put(json!({"status": "draft"})).await;
    assert!(
        again.revision != first.revision && again.revision != patched.revision,
        "a recreated document does not repeat a deleted one's revision"
    );
}

#[tokio::test]
async fn a_failed_write_leaves_the_stored_document_and_no_event() {
    let Some(w) = world().await else { return };
    let first = w.put(json!({"status": "draft"})).await;
    let big = json!({"x": "y".repeat(70 * 1024)});
    let err = w.write(w.file.id, Change::Merge(big)).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::PayloadTooLarge);
    let cmd = WriteMetadata {
        node: w.file.id,
        namespace: CONTRACT.into(),
        writer: MetadataWriter::User,
        change: Change::Replace(json!({"status": "signed"})),
    };
    let stale = |_: Option<&MetadataEntry>| Err(AppError::new(ErrorCode::PreconditionFailed, "x"));
    let err = write_metadata(&w.services, &w.alice, cmd, stale)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::PreconditionFailed);
    let stored = w.get(w.file.id).await.unwrap();
    assert_eq!(
        (stored.doc.into_value(), stored.revision),
        (json!({"status": "draft"}), first.revision)
    );
    assert_eq!(w.updates().await.len(), 1);
}

#[tokio::test]
async fn concurrent_first_writes_get_distinct_revisions() {
    let Some(w) = world().await else { return };
    let (a, b) = tokio::join!(
        w.write(w.file.id, Change::Merge(json!({"a": 1}))),
        w.write(w.file.id, Change::Merge(json!({"b": 2}))),
    );
    let mut revisions = [a.unwrap().revision, b.unwrap().revision];
    revisions.sort_unstable();
    assert_eq!(
        revisions[1],
        revisions[0] + 1,
        "the second write bumps the first"
    );
    let stored = w.get(w.file.id).await.unwrap();
    assert_eq!(
        stored.doc.into_value(),
        json!({"a": 1, "b": 2}),
        "no lost update"
    );
}

#[tokio::test]
async fn access_is_checked_against_the_node() {
    let Some(w) = world().await else { return };
    w.put(json!({"status": "draft"})).await;
    let bob = sign_in(&w.services, "bob").await;
    let err = get_metadata(&w.services, &bob, w.file.id, CONTRACT)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let cmd = WriteMetadata {
        node: w.file.id,
        namespace: CONTRACT.into(),
        writer: MetadataWriter::User,
        change: Change::Replace(json!({})),
    };
    let err = write_metadata(&w.services, &bob, cmd, any)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn metadata_survives_versions_restores_renames_and_moves() {
    let Some(w) = world().await else { return };
    let stored = w.put(json!({"status": "signed"})).await;
    let first = w.file.current_version.unwrap();

    upload(
        &w.services,
        &w.alice,
        UploadTarget::NewVersion { file: w.file.id },
        b"v2",
    )
    .await;
    assert_eq!(w.get(w.file.id).await.unwrap(), stored, "new version");
    let restore = VersionRef {
        file: w.file.id,
        version: first,
    };
    restore_version(&w.services, &w.alice, restore)
        .await
        .unwrap();
    assert_eq!(w.get(w.file.id).await.unwrap(), stored, "restore");
    let rename = tree::UpdateNode {
        name: Some("signed.pdf".into()),
        ..tree::UpdateNode::new(w.file.id)
    };
    tree::update_node(&w.services, &w.alice, rename, |_| Ok(()))
        .await
        .unwrap();
    assert_eq!(w.get(w.file.id).await.unwrap(), stored, "rename");
    let mv = tree::UpdateNode {
        parent: Some(w.root),
        ..tree::UpdateNode::new(w.file.id)
    };
    tree::update_node(&w.services, &w.alice, mv, |_| Ok(()))
        .await
        .unwrap();
    assert_eq!(w.get(w.file.id).await.unwrap(), stored, "move");
}

#[tokio::test]
async fn a_copy_duplicates_every_copied_nodes_documents() {
    let Some(w) = world().await else { return };
    w.put(json!({"status": "signed"})).await;
    let source_revision = w.put(json!({"status": "signed"})).await.revision;
    w.write(w.folder.id, Change::Replace(json!({"kind": "folder"})))
        .await
        .unwrap();
    let cmd = tree::CopyNode {
        source: w.folder.id,
        parent: Some(w.root),
        name: Some("docs copy".into()),
    };
    let copy = tree::copy_node(&w.services, &w.alice, cmd)
        .await
        .unwrap()
        .node;
    let on_folder = w.get(copy.id).await.unwrap();
    assert_eq!(on_folder.doc.into_value(), json!({"kind": "folder"}));

    let file_copy: (uuid::Uuid,) =
        sqlx::query_as("SELECT id FROM nodes WHERE parent_id = $1 AND name = 'contract.pdf'")
            .bind(copy.id.as_uuid())
            .fetch_one(w.db.db.pool())
            .await
            .unwrap();
    let copied = w.get(NodeId::from_uuid(file_copy.0)).await.unwrap();
    assert_eq!(copied.doc.into_value(), json!({"status": "signed"}));
    assert_eq!(copied.revision, 1, "a copy starts over");
    assert_eq!(copied.updated_by, SubjectId::new("alice"));
    assert_eq!(
        w.get(w.file.id).await.unwrap().revision,
        source_revision,
        "the source keeps its own"
    );
}
