//! The file tree against PostgreSQL (tasks 6.1-6.5): `TreeRepo` and `StarRepo` driven through
//! the tree use cases.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh, migrated database. Files are seeded with SQL (blob, node,
//! version), since writing versions belongs to the upload path.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod usage_support;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::auth::Caller;
use rustdrive_application::auth::TenantResolver;
use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::fakes::{
    BlobCalls, FakeAuditLog, FakeBlobStore, FakeClock, FakeHooks, FakeKms, FakeSingletonLock,
};
use rustdrive_application::jobs::{SingletonRunner, Step};
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::Clock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::ports::tree_repo::{ChildOrder, ChildOrderKey, ChildQuery};
use rustdrive_application::usecases::drives;
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::tree::{
    self, CopyNode, CreateFolder, ListChildren, NodeView, TrashPurge, UpdateNode,
};
use rustdrive_application::{ErrorCode, RequestContext, Services, Settings};
use rustdrive_domain::{
    DepthLimit, DriveId, DriveRole, NewEvent, NewNode, Node, NodeId, NodeKind, NodeName, OrgId,
    Role, Scope, SubjectId,
};
use rustdrive_postgres::{Database, DbSettings, PgAuthz, PgRateLimiter, PgUnitOfWork};
use sqlx::Connection;
use uuid::Uuid;

struct World {
    services: Services,
    clock: Arc<FakeClock>,
    blobs: Arc<FakeBlobStore>,
    provisioner: Provisioner,
    /// Last, so the database is dropped after everything holding its pool.
    db: TestDb,
}

async fn world() -> Option<World> {
    world_with(DepthLimit::DEFAULT).await
}

async fn world_with(max_depth: DepthLimit) -> Option<World> {
    let db = fresh_db().await?;
    db.migrate().await.unwrap();
    let kms = Arc::new(FakeKms);
    let clock = Arc::new(FakeClock::default());
    let blobs = Arc::new(FakeBlobStore::default());
    let services = Services {
        uow: Arc::new(PgUnitOfWork::new(&db)),
        authz: Arc::new(PgAuthz::new(&db)),
        blobs: blobs.clone(),
        keys: rustdrive_application::content::ContentKeys::new(kms.clone()),
        kms,
        audit: Arc::new(FakeAuditLog::default()),
        hooks: Arc::new(FakeHooks::default()),
        clock: clock.clone(),
        ids: Arc::new(UuidV7Ids),
        relationships: Relationships::without_graph(Arc::new(PgUnitOfWork::new(&db))),
        rate_limiter: Arc::new(PgRateLimiter::new(&db)),
        search: Arc::new(rustdrive_postgres::PgSearchIndex::new(&db)),
        schemas: Arc::new(rustdrive_application::metadata_schemas::JsonSchemaValidator::new()),
        routes: rustdrive_application::tenancy::RoutingKeys::local(),
        settings: Settings {
            max_depth,
            ..Settings::default()
        },
    };
    let provisioner = Provisioner::new(&services, KmsKeyId("test-master".into()));
    Some(World {
        services,
        clock,
        blobs,
        provisioner,
        db,
    })
}

impl World {
    async fn sign_in(&self, subject: &str) -> RequestContext {
        let roles = BTreeSet::from([Role::Member]);
        let caller = Caller {
            org: OrgId::new("acme"),
            subject: SubjectId::new(subject),
            roles: roles.clone(),
        };
        let tenant = self.provisioner.resolve(&caller).await.unwrap();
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

    /// The caller's personal drive and its root.
    async fn home(&self, ctx: &RequestContext) -> (DriveId, NodeId) {
        let drive = drives::list_drives(&self.services, ctx).await.unwrap()[0]
            .drive
            .clone();
        (drive.id, drive.root)
    }

    async fn folder(&self, ctx: &RequestContext, parent: NodeId, name: &str) -> Node {
        let cmd = CreateFolder {
            parent,
            name: name.into(),
        };
        tree::create_folder(&self.services, ctx, cmd).await.unwrap()
    }

    /// Seeds file `name` of `size` bytes in `parent` with one version and a blob with one
    /// reference. Returns the file's and the blob's IDs.
    async fn file(
        &self,
        ctx: &RequestContext,
        parent: NodeId,
        name: &str,
        size: i64,
    ) -> (NodeId, Uuid) {
        let (node, version, blob) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let tenant = ctx.tenant.as_uuid();
        let mut tx = self.db.pool().begin().await.unwrap();
        sqlx::query(
            "INSERT INTO blobs (tenant_id, id, object_key, size, refcount, wrapped_dek, \
             kek_version, cipher, segment_size) \
             VALUES ($1, $2, $2::text, $3, 1, '\\x00', 1, 'xchacha20poly1305', 65536)",
        )
        .bind(tenant)
        .bind(blob)
        .bind(size)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO nodes (tenant_id, id, drive_id, parent_id, kind, name, path, depth, \
             size, mime_type, current_version_id, created_by) \
             SELECT $1, $2, p.drive_id, p.id, 'file', $4, p.path || text2ltree(replace($2::text, '-', '')), \
             p.depth + 1, $5, 'application/pdf', $6, 'alice' \
             FROM nodes p WHERE p.tenant_id = $1 AND p.id = $3",
        )
        .bind(tenant)
        .bind(node)
        .bind(parent.as_uuid())
        .bind(name)
        .bind(size)
        .bind(version)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO versions (tenant_id, id, node_id, number, blob_id, size, mime_type, \
             created_by) VALUES ($1, $2, $3, 1, $4, $5, 'application/pdf', 'alice')",
        )
        .bind(tenant)
        .bind(version)
        .bind(node)
        .bind(blob)
        .bind(size)
        .execute(&mut *tx)
        .await
        .unwrap();
        usage_support::count_seeded(&mut tx, tenant, "alice", size).await;
        tx.commit().await.unwrap();
        (NodeId::from_uuid(node), blob)
    }

    async fn count(&self, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql)
            .fetch_one(self.db.pool())
            .await
            .unwrap()
    }

    async fn refcount(&self, blob: Uuid) -> i64 {
        sqlx::query_scalar("SELECT refcount FROM blobs WHERE id = $1")
            .bind(blob)
            .fetch_one(self.db.pool())
            .await
            .unwrap()
    }

    async fn events(&self, kind: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM events WHERE kind = $1")
            .bind(kind)
            .fetch_one(self.db.pool())
            .await
            .unwrap()
    }

    async fn get(&self, ctx: &RequestContext, id: NodeId) -> Node {
        tree::get_node(&self.services, ctx, id).await.unwrap().node
    }

    async fn exists(&self, id: NodeId) -> bool {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM nodes WHERE id = $1")
            .bind(id.as_uuid())
            .fetch_one(self.db.pool())
            .await
            .unwrap()
            == 1
    }

    /// Every page of a listing with `page_size` items per page.
    async fn list_all(
        &self,
        ctx: &RequestContext,
        parent: NodeId,
        order: ChildOrder,
        page_size: u16,
    ) -> Vec<String> {
        let mut names = Vec::new();
        let mut page = PageRequest::first(page_size);
        loop {
            let cmd = ListChildren {
                parent,
                query: ChildQuery {
                    order,
                    trashed: false,
                },
                page: page.clone(),
            };
            let listed = tree::list_children(&self.services, ctx, cmd).await.unwrap();
            assert!(listed.items.len() <= usize::from(page_size));
            names.extend(listed.items.into_iter().map(|v| v.node.name.to_string()));
            match listed.next {
                Some(cursor) => page = PageRequest::after(cursor, page_size),
                None => return names,
            }
        }
    }
}

async fn patch(w: &World, ctx: &RequestContext, cmd: UpdateNode) -> Result<NodeView, ErrorCode> {
    tree::update_node(&w.services, ctx, cmd, |_| Ok(()))
        .await
        .map_err(|e| e.code())
}

fn move_to(id: NodeId, parent: NodeId) -> UpdateNode {
    UpdateNode {
        parent: Some(parent),
        ..UpdateNode::new(id)
    }
}

#[tokio::test]
async fn listings_order_and_page_through_every_child_once() {
    let Some(w) = world().await else { return };
    let alice = w.sign_in("alice").await;
    let (_, root) = w.home(&alice).await;
    for name in ["beta", "Alpha", "a|pipe"] {
        w.folder(&alice, root, name).await;
    }
    for (name, size) in [("b.pdf", 30), ("A.pdf", 10), ("c.pdf", 20), ("d.pdf", 20)] {
        w.file(&alice, root, name, size).await;
    }

    let by_name = ChildOrder::default();
    let names = w.list_all(&alice, root, by_name, 2).await;
    assert_eq!(
        names,
        [
            "Alpha", "a|pipe", "beta", "A.pdf", "b.pdf", "c.pdf", "d.pdf"
        ],
        "folders first, then byte order"
    );

    let by_size = ChildOrder {
        key: ChildOrderKey::Size,
        descending: true,
        folders_first: false,
    };
    let names = w.list_all(&alice, root, by_size, 3).await;
    assert_eq!(&names[..4], ["b.pdf", "d.pdf", "c.pdf", "A.pdf"]);
    assert_eq!(names.len(), 7);

    let by_modified = ChildOrder {
        key: ChildOrderKey::Modified,
        descending: false,
        folders_first: true,
    };
    let names = w.list_all(&alice, root, by_modified, 1).await;
    assert_eq!(names.len(), 7);
    assert_eq!(BTreeSet::from_iter(names.iter()).len(), 7, "no child twice");
}

#[tokio::test]
async fn the_unique_index_turns_a_racing_duplicate_into_a_name_conflict() {
    let Some(w) = world().await else { return };
    let alice = w.sign_in("alice").await;
    let (_, root) = w.home(&alice).await;
    let first = w.folder(&alice, root, "Reports").await;

    let mut tx = w.services.uow.begin().await.unwrap();
    let mut dup = first.clone();
    dup.id = NodeId::from_uuid(Uuid::now_v7());
    let err = tx.tree().insert(&dup).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NameConflict);
    drop(tx);

    let err = tree::create_folder(
        &w.services,
        &alice,
        CreateFolder {
            parent: root,
            name: "Reports".into(),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NameConflict);
}

#[tokio::test]
async fn a_rolled_back_transaction_leaves_no_node_and_no_event() {
    let Some(w) = world().await else { return };
    let alice = w.sign_in("alice").await;
    let (_, root) = w.home(&alice).await;
    let before = w.count("SELECT count(*) FROM events").await;

    let mut tx = w.services.uow.begin().await.unwrap();
    let parent = tx.tree().get(alice.tenant, root).await.unwrap().unwrap();
    let new = NewNode {
        id: NodeId::from_uuid(Uuid::now_v7()),
        kind: NodeKind::Folder,
        name: NodeName::parse("ghost").unwrap(),
        created_by: alice.subject.clone(),
        at: w.clock.now(),
    };
    let node = Node::child_of(&parent, new, DepthLimit::DEFAULT).unwrap();
    tx.tree().insert(&node).await.unwrap();
    let event =
        NewEvent::new(alice.tenant, rustdrive_domain::EventKind::FileCreated, None).node(&node);
    tx.events().append(&event).await.unwrap();
    tx.rollback().await.unwrap();

    assert!(!w.exists(node.id).await);
    assert_eq!(w.count("SELECT count(*) FROM events").await, before);
}

#[tokio::test]
async fn moves_recompute_the_subtree_and_refuse_cycles_and_depth() {
    let Some(w) = world_with(DepthLimit::new(4)).await else {
        return;
    };
    let alice = w.sign_in("alice").await;
    let (_, root) = w.home(&alice).await;
    let a = w.folder(&alice, root, "A").await;
    let child = w.folder(&alice, a.id, "child").await;
    let (doc, _) = w.file(&alice, child.id, "doc.pdf", 1).await;
    let b = w.folder(&alice, root, "B").await;
    let b1 = w.folder(&alice, b.id, "b1").await;

    let moved = patch(&w, &alice, move_to(a.id, b.id)).await.unwrap();
    assert_eq!((moved.node.parent, moved.node.depth), (Some(b.id), 2));
    assert_eq!(w.get(&alice, doc).await.depth, 4);
    let mut tx = w.services.uow.begin().await.unwrap();
    assert_eq!(
        tx.tree().ancestors(alice.tenant, doc).await.unwrap(),
        [root, b.id, a.id, child.id]
    );
    assert_eq!(
        tx.tree().subtree_height(alice.tenant, a.id).await.unwrap(),
        2
    );
    drop(tx);

    assert_eq!(
        patch(&w, &alice, move_to(a.id, child.id))
            .await
            .unwrap_err(),
        ErrorCode::Cycle
    );
    assert_eq!(
        patch(&w, &alice, move_to(a.id, b1.id)).await.unwrap_err(),
        ErrorCode::DepthLimit,
        "A's subtree is 2 levels tall: under b1 its file would sit at depth 5"
    );
    assert_eq!(w.get(&alice, doc).await.depth, 4, "nothing moved");
    patch(&w, &alice, move_to(a.id, root)).await.unwrap();
    assert_eq!(w.get(&alice, doc).await.depth, 3);
    assert_eq!(w.events("file.moved").await, 2);
}

#[tokio::test]
async fn trash_restore_and_the_trash_listing() {
    let Some(w) = world().await else { return };
    let alice = w.sign_in("alice").await;
    let (drive, root) = w.home(&alice).await;
    let p = w.folder(&alice, root, "p").await;
    let inner = w.folder(&alice, p.id, "inner").await;
    let (f, _) = w.file(&alice, p.id, "f.pdf", 1).await;
    w.file(&alice, root, "f.pdf", 1).await;

    tree::trash_node(&w.services, &alice, f).await.unwrap();
    w.clock.advance(Duration::from_secs(1));
    tree::trash_node(&w.services, &alice, p.id).await.unwrap();
    assert!(w.get(&alice, inner.id).await.is_trashed());
    let trash = tree::list_trash(&w.services, &alice, drive, &PageRequest::first(1))
        .await
        .unwrap();
    assert_eq!(trash.items[0].node.id, p.id, "newest first");
    let rest = tree::list_trash(
        &w.services,
        &alice,
        drive,
        &PageRequest::after(trash.next.unwrap(), 1),
    )
    .await
    .unwrap();
    assert_eq!(rest.items[0].node.id, f);
    assert!(rest.next.is_none());

    // f's parent is trashed: it comes back at the drive root, renamed.
    let back = tree::restore_node(&w.services, &alice, f)
        .await
        .unwrap()
        .node;
    assert_eq!((back.parent, back.depth), (Some(root), 1));
    assert_eq!(back.name.as_str(), "f (1).pdf");
    // p comes back where it was, with its subtree.
    tree::restore_node(&w.services, &alice, p.id).await.unwrap();
    assert!(!w.get(&alice, inner.id).await.is_trashed());
    assert_eq!(w.events("file.restored").await, 2);
}

#[tokio::test]
async fn delete_releases_blobs_and_takes_versions_and_stars_along() {
    let Some(w) = world().await else { return };
    let alice = w.sign_in("alice").await;
    let (_, root) = w.home(&alice).await;
    let a = w.folder(&alice, root, "a").await;
    let (f, blob) = w.file(&alice, a.id, "f.pdf", 5).await;
    let star = UpdateNode {
        starred: Some(true),
        ..UpdateNode::new(f)
    };
    assert!(patch(&w, &alice, star).await.unwrap().starred);

    tree::delete_node(&w.services, &alice, a.id).await.unwrap();

    assert!(!w.exists(a.id).await && !w.exists(f).await);
    assert_eq!(w.refcount(blob).await, 0);
    assert_eq!(w.count("SELECT count(*) FROM versions").await, 0);
    assert_eq!(w.count("SELECT count(*) FROM node_stars").await, 0);
    assert_eq!(
        w.count("SELECT count(*) FROM events WHERE kind = 'file.deleted' AND audited")
            .await,
        1
    );
}

#[tokio::test]
async fn emptying_the_trash_with_an_item_trashed_before_its_folder_deletes_both() {
    let Some(w) = world().await else { return };
    let alice = w.sign_in("alice").await;
    let (drive, root) = w.home(&alice).await;
    let p = w.folder(&alice, root, "p").await;
    let (x, blob) = w.file(&alice, p.id, "x.pdf", 1).await;
    tree::trash_node(&w.services, &alice, x).await.unwrap();
    // The folder is trashed later, so the trash lists it first.
    w.clock.advance(Duration::from_secs(1));
    tree::trash_node(&w.services, &alice, p.id).await.unwrap();

    let items = tree::empty_trash(&w.services, &alice, drive).await.unwrap();

    assert_eq!((items.items, items.kept), (2, 0));
    assert!(!w.exists(p.id).await && !w.exists(x).await);
    assert_eq!(w.refcount(blob).await, 0);
    assert_eq!(w.events("trash.emptied").await, 1);
}

#[tokio::test]
async fn restoring_an_item_whose_folder_was_deleted_lands_at_the_drive_root() {
    let Some(w) = world().await else { return };
    let alice = w.sign_in("alice").await;
    let (_, root) = w.home(&alice).await;
    let p = w.folder(&alice, root, "p").await;
    let inner = w.folder(&alice, p.id, "inner").await;
    let (f, blob) = w.file(&alice, inner.id, "f.pdf", 1).await;
    tree::trash_node(&w.services, &alice, inner.id)
        .await
        .unwrap();

    tree::delete_node(&w.services, &alice, p.id).await.unwrap();

    assert!(!w.exists(p.id).await);
    let kept = w.get(&alice, inner.id).await;
    assert!(kept.is_trashed(), "still in the trash");
    assert_eq!(w.refcount(blob).await, 1);
    let back = tree::restore_node(&w.services, &alice, inner.id)
        .await
        .unwrap()
        .node;
    assert_eq!((back.parent, back.depth), (Some(root), 1));
    let child = w.get(&alice, f).await;
    assert!(!child.is_trashed());
    assert_eq!(child.depth, 2);
}

#[tokio::test]
async fn a_shared_drive_member_cannot_delete_or_empty_the_trash() {
    let Some(w) = world().await else { return };
    let olga = w.sign_in("olga").await;
    let bob = w.sign_in("bob").await;
    let team = drives::create_shared_drive(&w.services, &olga, "Team".into())
        .await
        .unwrap()
        .drive;
    drives::put_member(
        &w.services,
        &olga,
        team.id,
        bob.subject.clone(),
        DriveRole::Member,
    )
    .await
    .unwrap();
    let doc = w.folder(&bob, team.root, "doc").await;
    tree::trash_node(&w.services, &bob, doc.id).await.unwrap();

    let err = tree::delete_node(&w.services, &bob, doc.id)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    let err = tree::empty_trash(&w.services, &bob, team.id)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    assert!(w.exists(doc.id).await);

    assert_eq!(
        tree::empty_trash(&w.services, &olga, team.id)
            .await
            .unwrap()
            .items,
        1
    );
    assert!(!w.exists(doc.id).await);
}

#[tokio::test]
async fn the_purge_deletes_expired_trash_with_a_fake_clock() {
    let Some(w) = world().await else { return };
    let alice = w.sign_in("alice").await;
    let (_, root) = w.home(&alice).await;
    let old = w.folder(&alice, root, "old").await;
    let (f, blob) = w.file(&alice, old.id, "f.pdf", 3).await;
    tree::trash_node(&w.services, &alice, old.id).await.unwrap();
    w.clock.advance(Duration::from_hours(24 * 20));
    let recent = w.folder(&alice, root, "recent").await;
    tree::trash_node(&w.services, &alice, recent.id)
        .await
        .unwrap();
    w.clock.advance(Duration::from_hours(24 * 11));

    let purge = TrashPurge::new(
        w.services.uow.clone(),
        w.clock.clone(),
        w.services.settings.trash_retention,
    );
    let mut runner = SingletonRunner::new(Arc::new(FakeSingletonLock::default()), Arc::new(purge));
    assert_eq!(runner.step().await.unwrap(), Step::Ran);

    assert!(!w.exists(old.id).await && !w.exists(f).await);
    assert!(w.exists(recent.id).await);
    assert_eq!(w.refcount(blob).await, 0);
    assert_eq!(
        w.count("SELECT count(*) FROM events WHERE kind = 'file.deleted' AND actor_id IS NULL")
            .await,
        1
    );
}

/// Regression (retention R4): the purge read the 100 oldest expired items and stopped when it
/// could delete none, so 150 held ones stopped it for every other tenant of the shard.
#[tokio::test]
async fn held_trash_does_not_stop_the_purge_of_another_tenant() {
    use rustdrive_application::jobs::SingletonTask;

    let Some(w) = world().await else { return };
    let alice = w.sign_in("alice").await;
    let (_, root) = w.home(&alice).await;
    let seeded = "INSERT INTO nodes (tenant_id, id, drive_id, parent_id, kind, name, path, depth,
                                     created_by, trashed_at, trashed_by, trash_root_id)
                  SELECT p.tenant_id, i.id, p.drive_id, p.id, 'folder', 'old ' || i.n,
                         p.path || text2ltree(replace(i.id::text, '-', '')), p.depth + 1,
                         'alice', '2026-01-01'::timestamptz + i.n * interval '1 second',
                         'alice', i.id
                  FROM nodes p, (SELECT n, gen_random_uuid() AS id
                                 FROM generate_series(1, $2) n) i
                  WHERE p.id = $1";
    let trash = |root: NodeId, count: i32| {
        sqlx::query(seeded)
            .bind(root.as_uuid())
            .bind(count)
            .execute(w.db.pool())
    };
    trash(root, 150).await.unwrap();
    for sql in [
        "INSERT INTO legal_holds (tenant_id, id, name, reason, placed_by)
         VALUES ($1, '00000000-0000-4000-8000-000000000001', 'Case', 'litigation', 'admin')",
        "INSERT INTO legal_hold_targets (tenant_id, hold_id, kind, node_id, added_by)
         SELECT tenant_id, '00000000-0000-4000-8000-000000000001', 'drive', id, 'admin'
         FROM nodes WHERE tenant_id = $1 AND parent_id IS NULL",
    ] {
        let hold = sqlx::query(sql).bind(alice.tenant.as_uuid());
        hold.execute(w.db.pool()).await.unwrap();
    }
    // The other tenant's item is the newest of all.
    let zoe = Caller {
        org: OrgId::new("other"),
        subject: SubjectId::new("zoe"),
        roles: BTreeSet::from([Role::Member]),
    };
    let other = w.provisioner.resolve(&zoe).await.unwrap();
    let home = RequestContext {
        tenant: other,
        subject: zoe.subject,
        ..alice.clone()
    };
    let (_, home) = w.home(&home).await;
    trash(home, 151).await.unwrap();
    sqlx::query(
        "DELETE FROM nodes WHERE tenant_id = $1 AND name LIKE 'old %' AND name <> 'old 151'",
    )
    .bind(other.as_uuid())
    .execute(w.db.pool())
    .await
    .unwrap();

    let (uow, clock) = (w.services.uow.clone(), w.clock.clone());
    let purge = TrashPurge::new(uow, clock, w.services.settings.trash_retention);
    purge.tick(&mut Held(usize::MAX)).await.unwrap();

    let left = "SELECT count(*) FROM nodes WHERE trashed_at IS NOT NULL";
    assert_eq!(w.count(left).await, 150, "only the held items are left");
    let deleted = "SELECT count(*) FROM events WHERE kind = 'file.deleted'";
    assert_eq!(w.count(deleted).await, 1);
}

#[tokio::test]
async fn stars_are_per_user_and_listed_newest_first() {
    let Some(w) = world().await else { return };
    let alice = w.sign_in("alice").await;
    let (_, root) = w.home(&alice).await;
    let mut ids = Vec::new();
    for name in ["a", "b", "c"] {
        let id = w.folder(&alice, root, name).await.id;
        let star = UpdateNode {
            starred: Some(true),
            ..UpdateNode::new(id)
        };
        patch(&w, &alice, star).await.unwrap();
        ids.push(id);
    }

    let mut tx = w.services.uow.begin().await.unwrap();
    let stars = tx.stars();
    assert!(
        !stars
            .set(alice.tenant, &alice.subject, ids[0], true)
            .await
            .unwrap()
    );
    let first = stars
        .list(alice.tenant, &alice.subject, &PageRequest::first(2))
        .await
        .unwrap();
    let rest = stars
        .list(
            alice.tenant,
            &alice.subject,
            &PageRequest::after(first.next.clone().unwrap(), 2),
        )
        .await
        .unwrap();
    let mut listed = first.items;
    listed.extend(rest.items);
    let mut expected = ids.clone();
    expected.sort_unstable_by(|a, b| b.cmp(a));
    assert_eq!(listed, expected, "newest first");
    let bob = SubjectId::new("bob");
    assert_eq!(
        stars.starred_among(alice.tenant, &bob, &ids).await.unwrap(),
        []
    );
    assert!(
        stars
            .set(alice.tenant, &alice.subject, ids[1], false)
            .await
            .unwrap()
    );
    assert!(stars.starred_by_anyone(alice.tenant, ids[0]).await.unwrap());
    assert!(!stars.starred_by_anyone(alice.tenant, ids[1]).await.unwrap());
    assert!(!stars.starred_by_anyone(alice.tenant, root).await.unwrap());
}

#[tokio::test]
async fn copying_a_folder_subtree_writes_no_blob_bytes() {
    let Some(w) = world().await else { return };
    let alice = w.sign_in("alice").await;
    let (_, root) = w.home(&alice).await;
    let src = w.folder(&alice, root, "src").await;
    let inner = w.folder(&alice, src.id, "inner").await;
    w.folder(&alice, inner.id, "deep").await;

    let copy = CopyNode {
        source: src.id,
        parent: None,
        name: None,
    };
    let copied = tree::copy_node(&w.services, &alice, copy)
        .await
        .unwrap()
        .node;

    assert_eq!(copied.name.as_str(), "src (1)");
    let names = w
        .list_all(&alice, copied.id, ChildOrder::default(), 10)
        .await;
    assert_eq!(names, ["inner"]);
    let mut tx = w.services.uow.begin().await.unwrap();
    assert_eq!(
        tx.tree()
            .subtree_height(alice.tenant, copied.id)
            .await
            .unwrap(),
        2
    );
    drop(tx);
    assert_eq!(w.blobs.calls(), BlobCalls::default());
}

/// The reads behind filtered listings and the change feed: the children carrying a share of
/// the caller, a group or the organization, in listing order and resumable from any child's
/// cursor; the drives holding shared nodes; nodes by ID; quarantined ones.
#[tokio::test]
async fn shared_children_follow_the_share_index_in_listing_order() {
    let Some(w) = world().await else { return };
    let alice = w.sign_in("alice").await;
    let (drive, root) = w.home(&alice).await;
    let mut kids = Vec::new();
    for name in ["e", "d", "c", "b", "a"] {
        kids.push(w.folder(&alice, root, name).await);
    }
    let shares = [
        (&kids[0], "user", "bob"),
        (&kids[1], "user", "carol"),
        (&kids[2], "group", "0190a5e0-0000-7000-8000-000000000001"),
        (&kids[3], "org", "acme"),
        (&kids[4], "user", "bob"),
    ];
    for (node, kind, subject) in shares {
        sqlx::query(
            "INSERT INTO share_index (tenant_id, subject_kind, subject_id, node_id, role, \
             shared_by) VALUES ($1, $2, $3, $4, 'viewer', 'alice')",
        )
        .bind(alice.tenant.as_uuid())
        .bind(kind)
        .bind(subject)
        .bind(node.id.as_uuid())
        .execute(w.db.pool())
        .await
        .unwrap();
    }
    let bob = SubjectId::new("bob");
    let query = ChildQuery::default();
    let mut tx = w.services.uow.begin().await.unwrap();
    let repo = tx.tree();

    let first = repo
        .shared_children(alice.tenant, root, &bob, &query, &PageRequest::first(2))
        .await
        .unwrap();
    let names = |nodes: &[Node]| nodes.iter().map(|n| n.name.to_string()).collect::<Vec<_>>();
    assert_eq!(
        names(&first.items),
        ["a", "b"],
        "carol's share is not bob's"
    );
    let after_a = repo.child_cursor(&query, &first.items[0]);
    let rest = repo
        .shared_children(
            alice.tenant,
            root,
            &bob,
            &query,
            &PageRequest::after(after_a, 10),
        )
        .await
        .unwrap();
    assert_eq!(names(&rest.items), ["b", "c", "e"]);
    assert!(rest.next.is_none());

    assert_eq!(
        repo.shared_drives(alice.tenant, &bob).await.unwrap(),
        [drive]
    );
    assert_eq!(
        repo.shared_drives(alice.tenant, &SubjectId::new("dave"))
            .await
            .unwrap(),
        [drive],
        "the group and organization shares are candidates for anyone"
    );

    repo.quarantine(alice.tenant, kids[4].id).await.unwrap();
    let ids = [kids[0].id, kids[4].id, NodeId::from_uuid(Uuid::now_v7())];
    let live = repo.get_many(alice.tenant, &ids).await.unwrap();
    assert_eq!(names(&live), ["e"]);
    let held = repo.quarantined_among(alice.tenant, &ids).await.unwrap();
    assert_eq!(held, [kids[4].id]);
    let visible = repo
        .shared_children(alice.tenant, root, &bob, &query, &PageRequest::first(10))
        .await
        .unwrap();
    assert_eq!(
        names(&visible.items),
        ["b", "c", "e"],
        "quarantined: hidden"
    );
}

// --- large deletes in parts (phase 9, L16, task 8.5) --------------------------------------------

/// Folder `name` in `parent` holding folders `a` and `b` with three files each (nine nodes);
/// returns it with the files' blobs.
async fn big_folder(
    w: &World,
    ctx: &RequestContext,
    parent: NodeId,
    name: &str,
) -> (Node, Vec<Uuid>) {
    let big = w.folder(ctx, parent, name).await;
    let mut blobs = Vec::new();
    for sub in ["a", "b"] {
        let sub = w.folder(ctx, big.id, sub).await;
        for i in 0..3 {
            blobs.push(w.file(ctx, sub.id, &format!("f{i}.pdf"), 1).await.1);
        }
    }
    (big, blobs)
}

async fn purging(w: &World, id: NodeId) -> bool {
    sqlx::query_scalar("SELECT purging FROM nodes WHERE id = $1")
        .bind(id.as_uuid())
        .fetch_one(w.db.pool())
        .await
        .unwrap()
}

/// A singleton guard held for its next `.0` checks.
#[derive(Debug)]
struct Held(usize);

#[async_trait::async_trait]
impl rustdrive_application::ports::singleton_lock::SingletonGuard for Held {
    async fn still_held(&mut self) -> bool {
        let held = self.0 > 0;
        self.0 = self.0.saturating_sub(1);
        held
    }

    async fn release(self: Box<Self>) -> Result<(), rustdrive_application::AppError> {
        Ok(())
    }
}

#[tokio::test]
async fn a_large_delete_runs_in_parts_each_audited() {
    let Some(mut w) = world().await else { return };
    w.services.settings.delete_part_nodes = 2;
    let alice = w.sign_in("alice").await;
    let (_, root) = w.home(&alice).await;
    let (big, blobs) = big_folder(&w, &alice, root, "big").await;

    tree::delete_node(&w.services, &alice, big.id)
        .await
        .unwrap();

    assert!(!w.exists(big.id).await);
    assert_eq!(
        w.count("SELECT count(*) FROM nodes WHERE depth > 0").await,
        0
    );
    for blob in blobs {
        assert_eq!(w.refcount(blob).await, 0);
    }
    assert_eq!(w.events("file.deleted").await, 5);
    assert_eq!(
        w.count(
            "SELECT count(*) FROM events WHERE kind = 'file.deleted' AND payload ? 'partial' \
             AND actor_id = 'alice'"
        )
        .await,
        4
    );
}

/// The purge loses its lock after two parts: the half-deleted item stays in the trash, marked
/// purging, with every blob reference still matching its versions; restoring it is refused,
/// and the next run finishes it. An item left purging by a stopped user delete is finished
/// whatever its age.
#[tokio::test]
async fn a_purge_stopped_between_parts_refuses_restore_and_is_finished_later() {
    use rustdrive_application::jobs::SingletonTask;

    let Some(w) = world().await else { return };
    let alice = w.sign_in("alice").await;
    let (_, root) = w.home(&alice).await;
    let (big, blobs) = big_folder(&w, &alice, root, "big").await;
    let young = w.folder(&alice, root, "young").await;
    tree::trash_node(&w.services, &alice, big.id).await.unwrap();
    w.clock.advance(Duration::from_hours(24 * 31));
    tree::trash_node(&w.services, &alice, young.id)
        .await
        .unwrap();
    let purge = TrashPurge::new(
        w.services.uow.clone(),
        w.clock.clone(),
        w.services.settings.trash_retention,
    )
    .with_part_nodes(2);

    purge.tick(&mut Held(2)).await.unwrap();

    assert!(purging(&w, big.id).await);
    let left = "SELECT count(*) FROM nodes WHERE trashed_at IS NOT NULL AND name <> 'young'";
    assert_eq!(w.count(left).await, 5);
    let refs = "SELECT count(*) FROM blobs b WHERE refcount <> \
                (SELECT count(*) FROM versions v WHERE v.blob_id = b.id)";
    assert_eq!(w.count(refs).await, 0);
    let err = tree::restore_node(&w.services, &alice, big.id)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);

    sqlx::query("UPDATE nodes SET purging = true WHERE id = $1")
        .bind(young.id.as_uuid())
        .execute(w.db.pool())
        .await
        .unwrap();
    purge.tick(&mut Held(usize::MAX)).await.unwrap();

    assert!(!w.exists(big.id).await && !w.exists(young.id).await);
    for blob in blobs {
        assert_eq!(w.refcount(blob).await, 0);
    }
    let resumed = "SELECT count(*) FROM events WHERE kind = 'file.deleted' \
                   AND payload->>'reason' = 'delete_resumed'";
    assert_eq!(w.count(resumed).await, 1);
}

/// Regression (review of task 8.5): a large node trashed with its folder and deleted on its
/// own was left half deleted, and restoring the folder brought the rest back. Now a stopped
/// delete leaves it purging inside the folder's trash item, the folder cannot be restored,
/// the purge finishes the node, and the folder (not expired) can be restored afterwards; a
/// delete that runs to the end removes the node and leaves nothing purging.
#[tokio::test]
async fn a_node_trashed_with_its_folder_and_deleted_in_parts_blocks_the_folder_restore() {
    use rustdrive_application::jobs::SingletonTask;

    let Some(mut w) = world().await else { return };
    w.services.settings.delete_part_nodes = 2;
    let alice = w.sign_in("alice").await;
    let (_, root) = w.home(&alice).await;
    let p = w.folder(&alice, root, "p").await;
    let (x, x_blobs) = big_folder(&w, &alice, p.id, "x").await;
    let (y, _) = big_folder(&w, &alice, p.id, "y").await;
    tree::trash_node(&w.services, &alice, p.id).await.unwrap();

    tree::delete_node(&w.services, &alice, y.id).await.unwrap();

    assert!(!w.exists(y.id).await);
    assert_eq!(w.count("SELECT count(*) FROM nodes WHERE purging").await, 0);
    // x as a delete marks it, then one part of it: the purge's lock is lost after that part.
    sqlx::query("UPDATE nodes SET purging = true WHERE id = $1")
        .bind(x.id.as_uuid())
        .execute(w.db.pool())
        .await
        .unwrap();
    let purge = TrashPurge::new(
        w.services.uow.clone(),
        w.clock.clone(),
        w.services.settings.trash_retention,
    )
    .with_part_nodes(2);
    purge.tick(&mut Held(1)).await.unwrap();
    let x_left = "SELECT count(*) FROM nodes WHERE name IN ('x', 'a', 'b') \
                  OR name LIKE 'f_.pdf'";
    assert_eq!(w.count(x_left).await, 7, "half of x is gone");
    let refs = "SELECT count(*) FROM blobs b WHERE refcount <> \
                (SELECT count(*) FROM versions v WHERE v.blob_id = b.id)";
    assert_eq!(w.count(refs).await, 0);

    let err = tree::restore_node(&w.services, &alice, p.id)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);

    purge.tick(&mut Held(usize::MAX)).await.unwrap();

    assert!(!w.exists(x.id).await);
    assert!(w.exists(p.id).await, "not expired");
    assert_eq!(w.count(refs).await, 0);
    for blob in x_blobs {
        assert_eq!(w.refcount(blob).await, 0);
    }
    let resumed = "SELECT count(*) FROM events WHERE kind = 'file.deleted' \
                   AND payload->>'reason' = 'delete_resumed'";
    assert!(w.count(resumed).await > 1);
    tree::restore_node(&w.services, &alice, p.id).await.unwrap();
    assert_eq!(
        w.count("SELECT count(*) FROM nodes WHERE trashed_at IS NOT NULL")
            .await,
        0
    );
}

/// Only a trashed node can be marked purging.
#[tokio::test]
async fn a_live_node_cannot_be_marked_purging() {
    let Some(w) = world().await else { return };
    let alice = w.sign_in("alice").await;
    let (_, root) = w.home(&alice).await;
    let a = w.folder(&alice, root, "a").await;
    let mut tx = w.services.uow.begin().await.unwrap();

    let err = tx
        .tree()
        .mark_purging(alice.tenant, a.id)
        .await
        .unwrap_err();

    assert_eq!(err.code(), ErrorCode::Internal);
    assert!(!purging(&w, a.id).await);
}

/// A fresh database, dropped again when the test ends (pass or fail).
struct TestDb {
    db: Database,
    admin_url: String,
    name: String,
}

impl std::ops::Deref for TestDb {
    type Target = Database;
    fn deref(&self) -> &Database {
        &self.db
    }
}

impl Drop for TestDb {
    /// Ends every scenario with the usage counter sweep (quotas task 2.9).
    fn drop(&mut self) {
        usage_support::sweep_and_drop(&self.admin_url, &self.name);
    }
}

async fn fresh_db() -> Option<TestDb> {
    // The clock alone collides when tests start in the same microsecond (macOS clock
    // resolution); the process id and a counter make the name unique.
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
    let name = format!(
        "rd_tree_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    );
    let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
    // `name` is `rd_tree_` plus digits and underscores, so interpolating it is safe.
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut admin)
        .await
        .unwrap();
    let (base, _) = admin_url.rsplit_once('/').unwrap();
    let db = Database::connect_lazy(&DbSettings {
        url: format!("{base}/{name}"),
        max_connections: 16,
    })
    .unwrap();
    let db = TestDb {
        db,
        admin_url,
        name,
    };
    Some(db)
}

#[tokio::test]
async fn a_safe_save_merges_into_the_backup_with_reference_counts_and_names_kept() {
    let Some(w) = world().await else { return };
    w.clock.set(rustdrive_domain::Timestamp::now_utc());
    let alice = w.sign_in("alice").await;
    let (_, root) = w.home(&alice).await;
    let acme = w.folder(&alice, root, "Acme").await.id;
    let temp = w.folder(&alice, acme, "a.md.sb-temp").await.id;
    let (backup, old_blob) = w.file(&alice, acme, "a.md", 5).await;
    let (saved, new_blob) = w.file(&alice, temp, "a.md", 7).await;
    let rename = UpdateNode {
        name: Some("a.md.sb-backup".into()),
        ..UpdateNode::new(backup)
    };
    patch(&w, &alice, rename).await.unwrap();
    patch(&w, &alice, move_to(saved, acme)).await.unwrap();
    let node = |id| {
        let s = &w.services;
        let ctx = &alice;
        async move { tree::get_node(s, ctx, id).await.map(|v| v.node) }
    };
    let backup_node = node(backup).await.unwrap();

    let window = Duration::from_secs(30);
    let merged = tree::merge_safe_save(&w.services, &alice, &backup_node, window)
        .await
        .unwrap();

    assert!(merged);
    let file = node(backup).await.unwrap();
    assert_eq!(file.name.as_str(), "a.md");
    assert_eq!(file.size, 7);
    assert_eq!(node(saved).await.unwrap_err().code(), ErrorCode::NotFound);
    assert_eq!(
        w.count("SELECT count(*) FROM nodes WHERE name = 'a.md'")
            .await,
        1
    );
    let versions = "SELECT count(*) FROM versions WHERE node_id IN \
                    (SELECT id FROM nodes WHERE name = 'a.md')";
    assert_eq!(w.count(versions).await, 2);
    assert_eq!(w.refcount(old_blob).await, 1);
    assert_eq!(
        w.refcount(new_blob).await,
        1,
        "one more for the backup, one less for the saved file"
    );
    assert_eq!(w.events("version.created").await, 1);
    assert_eq!(w.events("file.deleted").await, 1);
    assert_eq!(w.events("file.renamed").await, 2);
    assert_eq!(
        w.count("SELECT count(*) FROM nodes WHERE trashed_at IS NOT NULL")
            .await,
        0
    );
}
