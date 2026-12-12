//! The S3 read adapters against PostgreSQL (W2-S3-READ, tasks 2.2): `ObjectKeyIndex` returns
//! exactly what the fake reference evaluator returns, for every prefix, delimiter, `after` and
//! page size over a tree with byte-order traps, trashed subtrees and a quarantined file; and
//! `BucketAliasRepo` inserts once, pages by name, deletes, and follows its folder's deletion.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database, dropped again afterwards.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;

use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::content::ContentKeys;
use rustdrive_application::fakes::{FakeAuditLog, FakeBlobStore, FakeHooks, FakeKms, FakeWorld};
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::ports::{Clock, KeyEntry, KeyQuery};
use rustdrive_application::usecases::drives;
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::{Services, Settings, UnitOfWork};
use rustdrive_domain::{
    BucketAlias, DriveSlug, NewNode, Node, NodeId, NodeKind, NodeName, OrgId, Role, Scope,
    SubjectId, TenantId, Trash,
};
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
        "rd_test_s3keys_{}_{}_{}",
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

/// Alice's tenant and personal drive root, on PostgreSQL.
struct Pg {
    _db: TestDb,
    uow: PgUnitOfWork,
    tenant: TenantId,
    root: Node,
}

async fn pg() -> Option<Pg> {
    let db = fresh_db().await?;
    let kms = Arc::new(FakeKms);
    let uow = PgUnitOfWork::new(&db.db);
    let services = Services {
        uow: Arc::new(uow.clone()),
        authz: Arc::new(PgAuthz::new(&db.db)),
        blobs: Arc::new(FakeBlobStore::default()),
        keys: ContentKeys::new(kms.clone()),
        kms,
        audit: Arc::new(FakeAuditLog::default()),
        hooks: Arc::new(FakeHooks::default()),
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidV7Ids),
        relationships: Relationships::without_graph(Arc::new(uow.clone())),
        rate_limiter: Arc::new(PgRateLimiter::new(&db.db)),
        search: Arc::new(rustdrive_postgres::PgSearchIndex::new(&db.db)),
        schemas: Arc::new(rustdrive_application::metadata_schemas::JsonSchemaValidator::new()),
        routes: rustdrive_application::tenancy::RoutingKeys::local(),
        settings: Settings::default(),
    };
    let roles = BTreeSet::from([Role::Member]);
    let caller = Caller {
        org: OrgId::new("acme"),
        subject: SubjectId::new("alice"),
        roles: roles.clone(),
    };
    let tenant = Provisioner::new(&services, KmsKeyId("test-master".into()))
        .resolve(&caller)
        .await
        .unwrap();
    let ctx = rustdrive_application::RequestContext {
        install_permissions: std::collections::BTreeSet::new(),
        tenant,
        subject: SubjectId::new("alice"),
        permissions: permissions_for(&roles),
        roles,
        scopes: BTreeSet::from([Scope::Read, Scope::Write]),
        request_id: None,
    };
    let drive = drives::list_drives(&services, &ctx).await.unwrap()[0]
        .drive
        .clone();
    let mut tx = uow.begin().await.unwrap();
    let root = tx.tree().get(tenant, drive.root).await.unwrap().unwrap();
    drop(tx);
    Some(Pg {
        _db: db,
        uow,
        tenant,
        root,
    })
}

async fn insert(uow: &dyn UnitOfWork, parent: &Node, name: &str, kind: NodeKind) -> Node {
    let new = NewNode {
        id: NodeId::from_uuid(Uuid::now_v7()),
        kind,
        name: NodeName::parse(name).unwrap(),
        created_by: SubjectId::new("alice"),
        at: SystemClock.now(),
    };
    let node = Node::child_of(parent, new, Settings::default().max_depth).unwrap();
    let mut tx = uow.begin().await.unwrap();
    tx.tree().insert(&node).await.unwrap();
    tx.commit().await.unwrap();
    node
}

/// The same tree in either store: byte-order neighbours of `/` (`a-z`, `a.txt`, `a0`, `a~`), a
/// non-ASCII name, nested and empty folders, a trashed subtree and a quarantined file.
async fn build(uow: &dyn UnitOfWork, tenant: TenantId, root: &Node) {
    for name in ["a.txt", "a-z", "a0", "a~", "é.txt", "b"] {
        insert(uow, root, name, NodeKind::File).await;
    }
    let a = insert(uow, root, "a", NodeKind::Folder).await;
    insert(uow, &a, "b", NodeKind::File).await;
    insert(uow, &a, "b.txt", NodeKind::File).await;
    let c = insert(uow, &a, "c", NodeKind::Folder).await;
    insert(uow, &c, "d", NodeKind::File).await;
    let deep = insert(uow, &c, "deep", NodeKind::Folder).await;
    insert(uow, &deep, "x", NodeKind::File).await;
    insert(uow, root, "empty", NodeKind::Folder).await;
    let gone = insert(uow, root, "gone", NodeKind::Folder).await;
    insert(uow, &gone, "inside", NodeKind::File).await;
    let infected = insert(uow, &a, "infected", NodeKind::File).await;
    hide(uow, tenant, &gone, &infected).await;
}

/// Trashes `gone` with its subtree and quarantines `infected`.
async fn hide(uow: &dyn UnitOfWork, tenant: TenantId, gone: &Node, infected: &Node) {
    let mut tx = uow.begin().await.unwrap();
    let trash = Trash {
        at: SystemClock.now(),
        by: SubjectId::new("alice"),
        root: gone.id,
    };
    tx.tree()
        .trash_subtree(tenant, gone.id, &trash)
        .await
        .unwrap();
    tx.tree().quarantine(tenant, infected.id).await.unwrap();
    tx.commit().await.unwrap();
}

async fn keys(uow: &dyn UnitOfWork, tenant: TenantId, query: &KeyQuery) -> Vec<String> {
    let mut tx = uow.begin().await.unwrap();
    let entries = tx.object_keys().list(tenant, query).await.unwrap();
    entries
        .iter()
        .map(|e| match e {
            KeyEntry::Object { key, node } => format!("{key}#{}", node.name.as_str()),
            KeyEntry::CommonPrefix(p) => format!("[{p}]"),
        })
        .collect()
}

#[tokio::test]
async fn key_order_listing_matches_the_reference_evaluator() {
    let Some(pg) = pg().await else {
        return;
    };
    let world = FakeWorld::new();
    let (_, fake_root) = world.personal_drive("alice").await;
    build(&pg.uow, pg.tenant, &pg.root).await;
    build(world.uow.as_ref(), world.tenant(), &fake_root).await;

    let prefixes = [
        "",
        "a",
        "a/",
        "a/b",
        "a/c/",
        "a/c/deep/",
        "a-",
        "é",
        "gone/",
        "nope/",
        "a.txt/",
    ];
    let afters = [
        None,
        Some(""),
        Some("a"),
        Some("a.txt"),
        Some("a/"),
        Some("a/b"),
        Some("a/c/"),
        Some("a/c/d"),
        Some("a/c/deep/x"),
        Some("b"),
        Some("zzz"),
    ];
    let mut compared = 0;
    for prefix in prefixes {
        for delimiter in [false, true] {
            for after in afters {
                for limit in [1, 2, 3, 100] {
                    let query = |root: &Node| KeyQuery {
                        root: root.id,
                        prefix: prefix.into(),
                        delimiter,
                        after: after.map(Into::into),
                        limit,
                    };
                    let expected =
                        keys(world.uow.as_ref(), world.tenant(), &query(&fake_root)).await;
                    let actual = keys(&pg.uow, pg.tenant, &query(&pg.root)).await;
                    assert_eq!(actual, expected, "{prefix:?} {delimiter} {after:?} {limit}");
                    compared += 1;
                }
            }
        }
    }
    assert_eq!(compared, prefixes.len() * 2 * afters.len() * 4);
    let all = KeyQuery {
        root: pg.root.id,
        prefix: String::new(),
        delimiter: false,
        after: None,
        limit: 100,
    };
    let flat: Vec<String> = keys(&pg.uow, pg.tenant, &all)
        .await
        .into_iter()
        .map(|k| k.split_once('#').unwrap().0.to_owned())
        .collect();
    assert_eq!(
        flat,
        [
            "a-z",
            "a.txt",
            "a/b",
            "a/b.txt",
            "a/c/d",
            "a/c/deep/x",
            "a0",
            "a~",
            "b",
            "é.txt"
        ]
    );
}

#[tokio::test]
async fn bucket_aliases_insert_once_page_by_name_and_go_with_their_folder() {
    let Some(pg) = pg().await else {
        return;
    };
    let folder = insert(&pg.uow, &pg.root, "Invoices", NodeKind::Folder).await;
    let alias = |name: &str| BucketAlias {
        tenant: pg.tenant,
        name: DriveSlug::parse(name).unwrap(),
        node: folder.id,
        created_by: SubjectId::new("root"),
        created_at: SystemClock.now(),
    };
    let mut tx = pg.uow.begin().await.unwrap();
    for name in ["invoices", "bills", "receipts"] {
        assert!(tx.bucket_aliases().insert(&alias(name)).await.unwrap());
    }
    assert!(
        !tx.bucket_aliases().insert(&alias("bills")).await.unwrap(),
        "taken"
    );
    let got = tx
        .bucket_aliases()
        .get(pg.tenant, &DriveSlug::parse("bills").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.node, folder.id);
    let first = tx
        .bucket_aliases()
        .list(pg.tenant, &PageRequest::first(2))
        .await
        .unwrap();
    let names: Vec<&str> = first.items.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["bills", "invoices"]);
    let rest = tx
        .bucket_aliases()
        .list(pg.tenant, &PageRequest::after(first.next.unwrap(), 2))
        .await
        .unwrap();
    assert_eq!(rest.items.len(), 1);
    assert_eq!(rest.next, None);
    let invoices = DriveSlug::parse("invoices").unwrap();
    assert!(
        tx.bucket_aliases()
            .delete(pg.tenant, &invoices)
            .await
            .unwrap()
    );
    assert!(
        !tx.bucket_aliases()
            .delete(pg.tenant, &invoices)
            .await
            .unwrap()
    );
    tx.tree()
        .delete_subtree(pg.tenant, folder.id)
        .await
        .unwrap();
    let left = tx
        .bucket_aliases()
        .list(pg.tenant, &PageRequest::first(10))
        .await
        .unwrap();
    assert!(
        left.items.is_empty(),
        "the folder's deletion removes its aliases"
    );
    tx.commit().await.unwrap();
}
