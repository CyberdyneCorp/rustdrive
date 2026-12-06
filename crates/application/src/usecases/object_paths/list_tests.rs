use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rustdrive_domain::{Access, DriveId, NewNode, Node, NodeId, NodeKind, NodeName, Protocol};
use rustdrive_domain::{EventKind, SubjectId};

use super::*;
use crate::context::RequestContext;
use crate::credentials::CredentialScope;
use crate::error::{AppError, ErrorCode};
use crate::fakes::FakeWorld;
use crate::ports::{AuthzPort, Clock, IdGen};
use crate::uow::UnitOfWork;
use crate::usecases::download::testing::seed_file;
use crate::usecases::object_paths::resolve_bucket;

/// The world's authorization, except that `hidden` nodes are unreadable and `down` makes
/// every node answer unavailable.
#[derive(Debug)]
struct Hiding {
    inner: Arc<dyn AuthzPort>,
    hidden: Mutex<Vec<NodeId>>,
    down: Mutex<bool>,
}

#[async_trait]
impl AuthzPort for Hiding {
    async fn node_access(
        &self,
        ctx: &RequestContext,
        node: NodeId,
    ) -> Result<Option<Access>, AppError> {
        if *self.down.lock().unwrap() {
            return Err(AppError::new(ErrorCode::Unavailable, "graph down"));
        }
        if self.hidden.lock().unwrap().contains(&node) {
            return Ok(None);
        }
        self.inner.node_access(ctx, node).await
    }

    async fn drive_access(
        &self,
        ctx: &RequestContext,
        drive: DriveId,
    ) -> Result<Option<Access>, AppError> {
        self.inner.drive_access(ctx, drive).await
    }

    async fn readable_drives(
        &self,
        ctx: &RequestContext,
    ) -> Result<Vec<(DriveId, Access)>, AppError> {
        self.inner.readable_drives(ctx).await
    }
}

struct Tree {
    world: FakeWorld,
    services: Services,
    authz: Arc<Hiding>,
    root: Node,
}

impl Tree {
    async fn new() -> Self {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let authz = Arc::new(Hiding {
            inner: world.services.authz.clone(),
            hidden: Mutex::default(),
            down: Mutex::default(),
        });
        let services = Services {
            authz: authz.clone(),
            ..world.services.clone()
        };
        Self {
            world,
            services,
            authz,
            root,
        }
    }

    async fn add(&self, parent: &Node, name: &str, kind: NodeKind) -> Node {
        let new = NewNode {
            id: NodeId::from_uuid(self.world.ids.next()),
            kind,
            name: NodeName::parse(name).unwrap(),
            created_by: SubjectId::new("alice"),
            at: self.world.clock.now(),
        };
        let node = Node::child_of(parent, new, self.world.services.settings.max_depth).unwrap();
        let mut tx = self.world.uow.begin().await.unwrap();
        tx.tree().insert(&node).await.unwrap();
        tx.commit().await.unwrap();
        node
    }

    /// `a.txt`, `a/b`, `a/c/d`, `a-z`, `empty/`; returns `a/`.
    async fn sample(&self) -> Node {
        let root = self.root.clone();
        self.add(&root, "a.txt", NodeKind::File).await;
        let a = self.add(&root, "a", NodeKind::Folder).await;
        self.add(&a, "b", NodeKind::File).await;
        let c = self.add(&a, "c", NodeKind::Folder).await;
        self.add(&c, "d", NodeKind::File).await;
        self.add(&root, "a-z", NodeKind::File).await;
        self.add(&root, "empty", NodeKind::Folder).await;
        a
    }

    async fn list_as(&self, principal: &Principal, req: ListObjects) -> ObjectListing {
        let bucket = resolve_bucket(&self.services, principal, "personal", Protocol::S3).await;
        list_objects(&self.services, principal, &bucket.unwrap(), req)
            .await
            .unwrap()
    }

    async fn list(&self, req: ListObjects) -> ObjectListing {
        let alice = self.world.principal("alice", CredentialScope::UNRESTRICTED);
        self.list_as(&alice, req).await
    }
}

fn req(prefix: &str, delimiter: bool, after: Option<&str>, max_keys: u16) -> ListObjects {
    ListObjects {
        prefix: prefix.into(),
        delimiter,
        after: after.map(Into::into),
        max_keys,
    }
}

/// Objects as keys and common prefixes as `[prefix]`, in listing order.
fn keys(listing: &ObjectListing) -> Vec<String> {
    let mut out: Vec<String> = listing.objects.iter().map(|o| o.key.clone()).collect();
    out.extend(listing.common_prefixes.iter().map(|p| format!("[{p}]")));
    out
}

#[tokio::test]
async fn flat_listings_are_in_key_order_and_delimiters_give_common_prefixes() {
    let tree = Tree::new().await;
    tree.sample().await;
    let flat = tree.list(req("", false, None, 100)).await;
    assert_eq!(keys(&flat), ["a-z", "a.txt", "a/b", "a/c/d"]);
    assert_eq!(flat.next_after, None);
    let level = tree.list(req("", true, None, 100)).await;
    assert_eq!(keys(&level), ["a-z", "a.txt", "[a/]", "[empty/]"]);
    let below = tree.list(req("a/", true, None, 100)).await;
    assert_eq!(keys(&below), ["a/b", "[a/c/]"]);
    assert_eq!(below.key_count(), 2);
}

#[tokio::test]
async fn pages_continue_after_the_last_key_until_nothing_is_left() {
    let tree = Tree::new().await;
    tree.sample().await;
    let mut seen = Vec::new();
    let mut after = None;
    loop {
        let page = tree.list(req("", false, after.as_deref(), 1)).await;
        seen.extend(keys(&page));
        match page.next_after {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    assert_eq!(seen, ["a-z", "a.txt", "a/b", "a/c/d"]);
    let page = tree.list(req("", false, None, 4)).await;
    assert_eq!(
        page.next_after, None,
        "an exactly full last page is not truncated"
    );
    let page = tree.list(req("", false, None, 0)).await;
    assert_eq!(page, ObjectListing::default());
}

#[tokio::test]
async fn unreadable_and_trashed_files_are_hidden() {
    let tree = Tree::new().await;
    let a = tree.sample().await;
    let secret = tree.add(&a, "secret", NodeKind::File).await;
    tree.authz.hidden.lock().unwrap().push(secret.id);
    let old = tree.add(&a, "old", NodeKind::File).await;
    let alice = tree.world.ctx("alice");
    crate::usecases::tree::trash_node(&tree.world.services, &alice, old.id)
        .await
        .unwrap();
    let flat = tree.list(req("a/", false, None, 100)).await;
    assert_eq!(keys(&flat), ["a/b", "a/c/d"]);
    // A hidden file does not use up a page: the next readable key fills it.
    let page = tree.list(req("a/", false, None, 2)).await;
    assert_eq!(keys(&page), ["a/b", "a/c/d"]);
    assert_eq!(page.next_after, None);
}

#[tokio::test]
async fn an_unavailable_graph_fails_the_listing_instead_of_hiding_or_showing() {
    let tree = Tree::new().await;
    tree.sample().await;
    let alice = tree.world.principal("alice", CredentialScope::UNRESTRICTED);
    let bucket = resolve_bucket(&tree.services, &alice, "personal", Protocol::S3)
        .await
        .unwrap();
    *tree.authz.down.lock().unwrap() = true;
    let err = list_objects(&tree.services, &alice, &bucket, req("", false, None, 10)).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::Unavailable);
}

#[tokio::test]
async fn a_folder_scoped_credential_lists_only_its_folder() {
    let tree = Tree::new().await;
    let a = tree.sample().await;
    let scoped = tree.world.principal(
        "alice",
        CredentialScope {
            read_only: true,
            root: Some(a.id),
        },
    );
    let top = tree.list_as(&scoped, req("", true, None, 100)).await;
    assert_eq!(keys(&top), ["[a/]"]);
    let after = tree.list_as(&scoped, req("", true, Some("a/"), 100)).await;
    assert_eq!(keys(&after), Vec::<String>::new());
    let flat = tree.list_as(&scoped, req("", false, None, 100)).await;
    assert_eq!(keys(&flat), ["a/b", "a/c/d"]);
    let inside = tree.list_as(&scoped, req("a/c/", false, None, 100)).await;
    assert_eq!(keys(&inside), ["a/c/d"]);
}

#[tokio::test]
async fn a_folder_scoped_credential_is_denied_a_prefix_outside_its_folder() {
    let tree = Tree::new().await;
    let a = tree.sample().await;
    let scoped = tree.world.principal(
        "alice",
        CredentialScope {
            read_only: false,
            root: Some(a.id),
        },
    );
    let bucket = resolve_bucket(&tree.services, &scoped, "personal", Protocol::S3)
        .await
        .unwrap();
    for prefix in ["a-", "b/", "z"] {
        let err = list_objects(
            &tree.services,
            &scoped,
            &bucket,
            req(prefix, true, None, 10),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden, "prefix {prefix}");
    }
    let denied = tree.world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denied.len(), 3);
    assert_eq!(denied[0].payload["operation"], "s3.list_objects_v2");
}

#[tokio::test]
async fn objects_carry_their_current_version() {
    let tree = Tree::new().await;
    let seeded = seed_file(&tree.world, &tree.root, "v.txt", &[b"one", b"two!"], 1024).await;
    let listing = tree.list(req("", false, None, 10)).await;
    let object = &listing.objects[0];
    assert_eq!(object.key, "v.txt");
    assert_eq!(object.version.as_ref(), Some(seeded.current()));
}
