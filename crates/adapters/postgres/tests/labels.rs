//! Labels against PostgreSQL (tasks 3.1 to 3.3): the catalog's case-insensitive names and
//! keyset pages, attach and detach with their `system.labels` events, labels following a copy
//! and a new version, tenant scoping, attaches and copies racing a deletion, and deleting a
//! label used by 10,000 nodes (and by a quarantined one) in one transaction. Authorization is the Postgres fallback (`PgAuthz`); the KMS and blob store are
//! the in-memory fakes.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database, dropped again afterwards.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Instant;

use bytes::Bytes;
use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::content::ContentKeys;
use rustdrive_application::fakes::{FakeAuditLog, FakeBlobStore, FakeHooks, FakeKms};
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::usecases::labels::{
    self, LabelChanges, NewLabel, attach_label, create_label, delete_label, detach_label,
    update_label,
};
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::upload::{SimpleUpload, simple_upload};
use rustdrive_application::usecases::{drives, tree};
use rustdrive_application::{ErrorCode, RequestContext, Services, Settings};
use rustdrive_domain::{Label, LabelId, LabelName, Node, NodeId, NodeName, OrgId, Role, Scope};
use rustdrive_domain::{SubjectId, UploadTarget};
use rustdrive_postgres::{Database, DbSettings, PgAuthz, PgRateLimiter, PgUnitOfWork};
use sqlx::Connection;
use uuid::Uuid;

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
        "rd_test_labels_{}_{}_{}",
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
        max_connections: 4,
    })
    .unwrap();
    db.migrate().await.unwrap();
    Some(TestDb {
        db,
        admin_url,
        name,
    })
}

/// Alice's drive with `root/A/report.txt`, and the tenant's admin.
struct World {
    db: TestDb,
    services: Services,
    alice: RequestContext,
    admin: RequestContext,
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
        schemas: Arc::new(rustdrive_application::metadata_schemas::JsonSchemaValidator::new()),
        routes: rustdrive_application::tenancy::RoutingKeys::local(),
        settings: Settings::default(),
    };
    let alice = sign_in(&services, "acme", "alice", Role::Member).await;
    let admin = sign_in(&services, "acme", "root", Role::Admin).await;
    let root = drives::list_drives(&services, &alice).await.unwrap()[0]
        .drive
        .root;
    let cmd = tree::CreateFolder {
        parent: root,
        name: "A".into(),
    };
    let folder = tree::create_folder(&services, &alice, cmd).await.unwrap();
    let file = upload(&services, &alice, new_file(folder.id), b"v1").await;
    Some(World {
        db,
        services,
        alice,
        admin,
        root,
        folder,
        file,
    })
}

async fn sign_in(services: &Services, org: &str, subject: &str, role: Role) -> RequestContext {
    let roles = BTreeSet::from([role]);
    let caller = Caller {
        org: OrgId::new(org),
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
        scopes: BTreeSet::from([Scope::Read, Scope::Write, Scope::Admin]),
        request_id: None,
    }
}

fn new_file(parent: NodeId) -> UploadTarget {
    UploadTarget::NewFile {
        parent,
        name: NodeName::parse("report.txt").unwrap(),
    }
}

async fn upload(s: &Services, ctx: &RequestContext, target: UploadTarget, data: &[u8]) -> Node {
    let cmd = SimpleUpload {
        target,
        mime_type: "text/plain".into(),
        body: Box::pin(futures::stream::iter([Ok(Bytes::copy_from_slice(data))])),
    };
    simple_upload(s, ctx, cmd).await.unwrap().node
}

impl World {
    async fn create(&self, name: &str) -> Result<Label, rustdrive_application::AppError> {
        let cmd = NewLabel {
            name: name.into(),
            color: "#2e7d32".into(),
        };
        create_label(&self.services, &self.alice, cmd).await
    }

    /// Every label name, read page by page with `size` labels per page.
    async fn all_names(&self, size: u16) -> Vec<String> {
        let mut names = Vec::new();
        let mut page = PageRequest::first(size);
        loop {
            let got = labels::list_labels(&self.services, &self.alice, &page)
                .await
                .unwrap();
            assert!(got.items.len() <= usize::from(size));
            names.extend(got.items.iter().map(|l| l.name.to_string()));
            match got.next {
                Some(cursor) => page = PageRequest::after(cursor, size),
                None => return names,
            }
        }
    }

    async fn labels_on(&self, nodes: &[NodeId]) -> Vec<Vec<String>> {
        let mut tx = self.services.uow.begin().await.unwrap();
        let of = tx
            .labels()
            .labels_of(self.alice.tenant, nodes)
            .await
            .unwrap();
        nodes
            .iter()
            .map(|n| {
                of.get(n)
                    .map(|ls| ls.iter().map(|l| l.name.to_string()).collect())
                    .unwrap_or_default()
            })
            .collect()
    }

    /// `(node, change)` of every `metadata.updated` event of `system.labels`, in order.
    async fn label_events(&self) -> Vec<(Uuid, String)> {
        sqlx::query_as(
            "SELECT node_id, payload->>'change' FROM events
             WHERE kind = 'metadata.updated' AND payload->>'namespace' = 'system.labels'
             ORDER BY seq",
        )
        .fetch_all(self.db.db.pool())
        .await
        .unwrap()
    }

    async fn count(&self, sql: &'static str, label: LabelId) -> i64 {
        sqlx::query_scalar(sql)
            .bind(label.to_string())
            .fetch_one(self.db.db.pool())
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn the_catalog_is_unique_ignoring_case_and_pages_by_name() {
    let Some(w) = world().await else { return };
    for name in ["finance", "Legal", "alpha", "beta_1", "Zeta"] {
        w.create(name).await.unwrap();
    }
    let err = w.create("FINANCE").await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NameConflict);
    let expected = ["alpha", "beta_1", "finance", "Legal", "Zeta"];
    assert_eq!(w.all_names(2).await, expected);
    assert_eq!(w.all_names(100).await, expected);

    let mut tx = w.services.uow.begin().await.unwrap();
    let legal = tx
        .labels()
        .find_by_name(w.alice.tenant, &LabelName::parse("LEGAL").unwrap())
        .await
        .unwrap()
        .unwrap();
    drop(tx);
    let rename = |name: &str| LabelChanges {
        name: Some(name.into()),
        color: Some("#FFFFFF".into()),
    };
    let err = update_label(&w.services, &w.admin, legal.id, rename("zeta"))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NameConflict);
    let renamed = update_label(&w.services, &w.admin, legal.id, rename("contracts"))
        .await
        .unwrap();
    assert_eq!(renamed.color.as_str(), "#ffffff");
    assert_eq!(renamed.created_at, legal.created_at);
    assert_eq!(
        w.all_names(3).await,
        ["alpha", "beta_1", "contracts", "finance", "Zeta"]
    );
    let audited = "SELECT count(*) FROM events
                   WHERE kind LIKE 'label.%' AND audited AND payload->>'label' = $1";
    assert_eq!(w.count(audited, legal.id).await, 2, "created and updated");
}

/// The catalog by use, unused labels last and ties by age: what a model is offered.
#[tokio::test]
async fn the_most_used_labels_come_first() {
    let Some(w) = world().await else { return };
    let mut ids = Vec::new();
    for name in ["unused", "twice", "once", "unused-too"] {
        ids.push(w.create(name).await.unwrap().id);
    }
    for (node, label) in [
        (w.file.id, ids[1]),
        (w.folder.id, ids[1]),
        (w.file.id, ids[2]),
    ] {
        attach_label(&w.services, &w.alice, node, label)
            .await
            .unwrap();
    }
    let stranger = sign_in(&w.services, "other", "eve", Role::Member).await;
    let most_used = async |tenant, limit| {
        let mut tx = w.services.uow.begin().await.unwrap();
        let labels = tx.labels().most_used(tenant, limit).await.unwrap();
        labels
            .iter()
            .map(|l| l.name.to_string())
            .collect::<Vec<_>>()
    };
    let all = ["twice", "once", "unused", "unused-too"];
    assert_eq!(most_used(w.alice.tenant, 10).await, all);
    assert_eq!(most_used(w.alice.tenant, 1).await, all[..1]);
    assert_eq!(most_used(stranger.tenant, 10).await.len(), 0);
}

#[tokio::test]
async fn labels_follow_their_nodes_and_every_change_is_evented() {
    let Some(w) = world().await else { return };
    let finance = w.create("finance").await.unwrap();
    let legal = w.create("legal").await.unwrap();
    let s = &w.services;
    attach_label(s, &w.alice, w.file.id, legal.id)
        .await
        .unwrap();
    attach_label(s, &w.alice, w.file.id, finance.id)
        .await
        .unwrap();
    attach_label(s, &w.alice, w.file.id, finance.id)
        .await
        .unwrap();
    attach_label(s, &w.alice, w.folder.id, finance.id)
        .await
        .unwrap();
    let nodes = [w.file.id, w.folder.id, w.root];
    assert_eq!(
        w.labels_on(&nodes).await,
        [vec!["finance", "legal"], vec!["finance"], vec![]]
    );

    // A copy of the folder carries the labels of the folder and of the file in it.
    let cmd = tree::CopyNode {
        source: w.folder.id,
        parent: Some(w.root),
        name: Some("A copy".into()),
    };
    let copy = tree::copy_node(s, &w.alice, cmd).await.unwrap().node;
    let copied_file: Uuid = sqlx::query_scalar("SELECT id FROM nodes WHERE parent_id = $1")
        .bind(copy.id.as_uuid())
        .fetch_one(w.db.db.pool())
        .await
        .unwrap();
    let copied_file = NodeId::from_uuid(copied_file);
    assert_eq!(
        w.labels_on(&[copy.id, copied_file]).await,
        [vec!["finance"], vec!["finance", "legal"]]
    );

    // A new version keeps them; detaching removes one.
    let version = UploadTarget::NewVersion { file: w.file.id };
    upload(s, &w.alice, version, b"v2").await;
    detach_label(s, &w.alice, w.file.id, legal.id)
        .await
        .unwrap();
    detach_label(s, &w.alice, w.file.id, legal.id)
        .await
        .unwrap();
    assert_eq!(w.labels_on(&[w.file.id]).await, [vec!["finance"]]);

    let file = w.file.id.as_uuid();
    let folder = w.folder.id.as_uuid();
    let changes = |node: Uuid, change: &str| (node, change.to_owned());
    assert_eq!(
        w.label_events().await,
        [
            changes(file, "attached"),
            changes(file, "attached"),
            changes(folder, "attached"),
            changes(file, "detached"),
        ],
        "repeats and copies record nothing"
    );
    let err = attach_label(s, &w.alice, w.file.id, LabelId::from_uuid(Uuid::now_v7()))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn another_tenants_labels_are_not_found() {
    let Some(w) = world().await else { return };
    let finance = w.create("finance").await.unwrap();
    let outsider = sign_in(&w.services, "globex", "olga", Role::Admin).await;
    assert_ne!(outsider.tenant, w.alice.tenant);
    let s = &w.services;

    let page = labels::list_labels(s, &outsider, &PageRequest::first(10))
        .await
        .unwrap();
    assert_eq!(page.items.len(), 0);
    let recolor = LabelChanges {
        color: Some("#000000".into()),
        ..LabelChanges::default()
    };
    let err = update_label(s, &outsider, finance.id, recolor)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let err = delete_label(s, &outsider, finance.id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    // The same name is free in the other tenant.
    let cmd = NewLabel {
        name: "Finance".into(),
        color: "#000000".into(),
    };
    create_label(s, &outsider, cmd).await.unwrap();
    // Olga's own file cannot carry Alice's label.
    let root = drives::list_drives(s, &outsider).await.unwrap()[0]
        .drive
        .root;
    let file = upload(s, &outsider, new_file(root), b"x").await;
    let err = attach_label(s, &outsider, file.id, finance.id)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    assert_eq!(w.all_names(10).await, ["finance"]);
}

/// A quarantined node loses the label like any other and gets its own `detached` event; the
/// deletion's `nodes` count matches the events written.
#[tokio::test]
async fn deleting_a_label_writes_the_event_of_a_quarantined_node_too() {
    let Some(w) = world().await else { return };
    let finance = w.create("finance").await.unwrap();
    for node in [w.file.id, w.folder.id] {
        attach_label(&w.services, &w.alice, node, finance.id)
            .await
            .unwrap();
    }
    let mut tx = w.services.uow.begin().await.unwrap();
    tx.tree()
        .quarantine(w.alice.tenant, w.file.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    delete_label(&w.services, &w.admin, finance.id)
        .await
        .unwrap();

    let attached = "SELECT count(*) FROM node_labels WHERE label_id::text = $1";
    assert_eq!(w.count(attached, finance.id).await, 0);
    let events = "SELECT count(*) FROM events
                  WHERE kind = 'metadata.updated' AND payload->>'label' = $1
                    AND payload->>'reason' = 'label_deleted' AND drive_id IS NOT NULL";
    assert_eq!(w.count(events, finance.id).await, 2);
    let counted = "SELECT (payload->>'nodes')::bigint FROM events
                   WHERE kind = 'label.deleted' AND payload->>'label' = $1";
    assert_eq!(w.count(counted, finance.id).await, 2);
}

/// An attach and a copy racing a deletion: the deletion locks the label, so the attach waits
/// and then answers 404, and the copy waits and then copies without the deleted label. No
/// `node_labels` row is left pointing at it.
#[tokio::test]
async fn attach_and_copy_racing_a_deletion_leave_no_trace_of_the_label() {
    let Some(w) = world().await else { return };
    let finance = w.create("finance").await.unwrap();
    let legal = w.create("legal").await.unwrap();
    let s = &w.services;
    for label in [finance.id, legal.id] {
        attach_label(s, &w.alice, w.file.id, label).await.unwrap();
    }
    let mut deleting = s.uow.begin().await.unwrap();
    deleting
        .labels()
        .delete(w.alice.tenant, finance.id)
        .await
        .unwrap()
        .unwrap();
    let copy = tree::CopyNode {
        source: w.file.id,
        parent: Some(w.root),
        name: Some("copy.txt".into()),
    };
    let commit_later = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        deleting.commit().await.unwrap();
    };
    let (attached, copied, ()) = tokio::join!(
        attach_label(s, &w.alice, w.folder.id, finance.id),
        tree::copy_node(s, &w.alice, copy),
        commit_later,
    );

    assert_eq!(attached.unwrap_err().code(), ErrorCode::NotFound);
    let copy = copied.unwrap().node;
    assert_eq!(w.labels_on(&[copy.id]).await, [vec!["legal"]]);
    let attached = "SELECT count(*) FROM node_labels WHERE label_id::text = $1";
    assert_eq!(w.count(attached, finance.id).await, 0);
}

/// Two renames at once: the second waits for the first and records the name the first one
/// wrote as its `old`, not the name it saw before waiting.
#[tokio::test]
async fn concurrent_renames_record_the_name_they_replaced() {
    let Some(w) = world().await else { return };
    let finance = w.create("finance").await.unwrap();
    let mut first = w.services.uow.begin().await.unwrap();
    let mut locked = first
        .labels()
        .get_for_update(w.alice.tenant, finance.id)
        .await
        .unwrap()
        .unwrap();
    locked.name = LabelName::parse("budget").unwrap();
    first.labels().update(&locked).await.unwrap();
    let commit_later = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        first.commit().await.unwrap();
    };
    let rename = LabelChanges {
        name: Some("costs".into()),
        color: None,
    };
    let (renamed, ()) = tokio::join!(
        update_label(&w.services, &w.admin, finance.id, rename),
        commit_later,
    );

    assert_eq!(renamed.unwrap().name.as_str(), "costs");
    let old: String = sqlx::query_scalar(
        "SELECT payload->'name'->>'old' FROM events
         WHERE kind = 'label.updated' AND payload->>'label' = $1",
    )
    .bind(finance.id.to_string())
    .fetch_one(w.db.db.pool())
    .await
    .unwrap();
    assert_eq!(old, "budget");
}

/// Folders inserted set-based under `parent`, each carrying `label`.
async fn seed_labeled(w: &World, parent: &Node, label: LabelId, count: i64) {
    let pool = w.db.db.pool();
    sqlx::query(
        "INSERT INTO nodes (tenant_id, id, drive_id, parent_id, kind, name, path, depth,
                            created_by)
         SELECT p.tenant_id, g.id, p.drive_id, p.id, 'folder', 'f' || g.n,
                p.path || text2ltree(replace(g.id::text, '-', '')), p.depth + 1, 'seed'
         FROM nodes p,
              (SELECT n, gen_random_uuid() AS id FROM generate_series(1, $3) AS n) AS g
         WHERE p.tenant_id = $1 AND p.id = $2",
    )
    .bind(parent.tenant.as_uuid())
    .bind(parent.id.as_uuid())
    .bind(count)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO node_labels (tenant_id, node_id, label_id, added_by)
         SELECT tenant_id, id, $3, 'seed' FROM nodes
         WHERE tenant_id = $1 AND parent_id = $2 AND created_by = 'seed'",
    )
    .bind(parent.tenant.as_uuid())
    .bind(parent.id.as_uuid())
    .bind(label.as_uuid())
    .execute(pool)
    .await
    .unwrap();
}

/// The labels spec's large case (decision C6): deleting a label on 10,000 nodes detaches it
/// and writes one `metadata.updated` per node, all in one transaction. The timing is printed
/// for the record (run with `--nocapture`).
#[tokio::test]
async fn deleting_a_label_on_ten_thousand_nodes_is_one_transaction() {
    const NODES: i64 = 10_000;
    let Some(w) = world().await else { return };
    let finance = w.create("finance").await.unwrap();
    let legal = w.create("legal").await.unwrap();
    seed_labeled(&w, &w.folder, finance.id, NODES).await;
    attach_label(&w.services, &w.alice, w.file.id, legal.id)
        .await
        .unwrap();

    let started = Instant::now();
    delete_label(&w.services, &w.admin, finance.id)
        .await
        .unwrap();
    let elapsed = started.elapsed();
    eprintln!("deleting a label on {NODES} nodes took {elapsed:?}");

    let attached = "SELECT count(*) FROM node_labels WHERE label_id::text = $1";
    assert_eq!(w.count(attached, finance.id).await, 0);
    assert_eq!(w.count(attached, legal.id).await, 1, "other labels stay");
    let events = "SELECT count(*) FROM events
                  WHERE kind = 'metadata.updated' AND payload->>'label' = $1
                    AND payload->>'reason' = 'label_deleted' AND drive_id IS NOT NULL";
    assert_eq!(w.count(events, finance.id).await, NODES);
    let transactions = "SELECT count(DISTINCT xid::text) FROM events
                        WHERE payload->>'label' = $1 AND kind <> 'label.created'";
    assert_eq!(w.count(transactions, finance.id).await, 1);
    let catalog = "SELECT count(*) FROM labels WHERE id::text = $1";
    assert_eq!(w.count(catalog, finance.id).await, 0);
}
