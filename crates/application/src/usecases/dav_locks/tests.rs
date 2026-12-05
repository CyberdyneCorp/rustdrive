use std::time::Duration;

use rustdrive_domain::{
    DavLock, DriveRole, LockDepth, LockScope, NewNode, Node, NodeId, NodeKind, NodeName, SubjectId,
};

use super::*;
use crate::credentials::{CredentialScope, Principal};
use crate::error::{AppError, ErrorCode};
use crate::fakes::FakeWorld;
use crate::ports::{Clock, IdGen};
use crate::uow::UnitOfWork;
use crate::usecases::object_paths::Resolved;
use crate::usecases::upload::testing::provision_keys;

const MAX: Duration = Duration::from_secs(3600);

/// A shared drive `team` organized by alice, with bob as a member (a writer), holding
/// `docs/` and `docs/a.txt`.
struct Fixture {
    world: FakeWorld,
    root: Node,
    docs: Node,
    file: Node,
}

async fn fixture() -> Fixture {
    let world = FakeWorld::new();
    let (drive, root) = world.shared_drive("team", "alice").await;
    world.add_member(drive.id, "bob", DriveRole::Member).await;
    let docs = add(&world, &root, "docs", NodeKind::Folder).await;
    let file = add(&world, &docs, "a.txt", NodeKind::File).await;
    Fixture {
        world,
        root,
        docs,
        file,
    }
}

async fn add(world: &FakeWorld, parent: &Node, name: &str, kind: NodeKind) -> Node {
    let new = NewNode {
        id: NodeId::from_uuid(world.ids.next()),
        kind,
        name: NodeName::parse(name).unwrap(),
        created_by: SubjectId::new("alice"),
        at: world.clock.now(),
    };
    let node = Node::child_of(parent, new, world.services.settings.max_depth).unwrap();
    let mut tx = world.uow.begin().await.unwrap();
    tx.tree().insert(&node).await.unwrap();
    tx.commit().await.unwrap();
    node
}

impl Fixture {
    fn who(&self, subject: &str) -> Principal {
        self.world.principal(subject, CredentialScope::UNRESTRICTED)
    }

    async fn lock(
        &self,
        subject: &str,
        node: &Node,
        scope: LockScope,
        depth: LockDepth,
    ) -> Result<DavLock, AppError> {
        let req = LockRequest {
            owner_info: Some("<D:href>mailto:x</D:href>".into()),
            scope,
            depth,
            timeout: Some(Duration::from_secs(60)),
        };
        let target = Resolved::Found(node.clone());
        lock(&self.world.services, &self.who(subject), &target, req, MAX).await
    }

    async fn exclusive(&self, subject: &str, node: &Node) -> DavLock {
        self.lock(subject, node, LockScope::Exclusive, LockDepth::Zero)
            .await
            .unwrap()
    }

    async fn blocking(
        &self,
        subject: &str,
        target: &Resolved,
        deep: bool,
        tokens: &[&DavLock],
    ) -> Option<DavLock> {
        let tokens: Vec<String> = tokens.iter().map(|l| l.token.to_string()).collect();
        conflicting(
            &self.world.services,
            &self.who(subject),
            target,
            deep,
            &tokens,
        )
        .await
        .unwrap()
    }

    async fn locks(&self) -> usize {
        self.world.uow.state().await.dav_locks.locks.len()
    }
}

fn found(node: &Node) -> Resolved {
    Resolved::Found(node.clone())
}

#[tokio::test]
async fn an_exclusive_lock_conflicts_with_every_other_lock_whoever_asks() {
    let fx = fixture().await;
    let held = fx.exclusive("alice", &fx.file).await;
    assert_eq!(
        held.expires_at,
        fx.world.clock.now() + Duration::from_secs(60)
    );
    for (who, scope) in [
        ("bob", LockScope::Exclusive),
        ("bob", LockScope::Shared),
        ("alice", LockScope::Exclusive),
    ] {
        let err = fx.lock(who, &fx.file, scope, LockDepth::Zero).await;
        assert_eq!(
            err.unwrap_err().code(),
            ErrorCode::Locked,
            "{who} {scope:?}"
        );
    }
    assert_eq!(fx.locks().await, 1);
}

#[tokio::test]
async fn shared_locks_coexist() {
    let fx = fixture().await;
    for who in ["alice", "bob"] {
        fx.lock(who, &fx.file, LockScope::Shared, LockDepth::Zero)
            .await
            .unwrap();
    }
    let err = fx
        .lock("bob", &fx.file, LockScope::Exclusive, LockDepth::Zero)
        .await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::Locked);
}

#[tokio::test]
async fn a_deep_lock_conflicts_with_locks_inside_and_below_it() {
    let fx = fixture().await;
    fx.exclusive("alice", &fx.file).await;
    let err = fx
        .lock("bob", &fx.docs, LockScope::Exclusive, LockDepth::Infinity)
        .await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::Locked, "inside");
    fx.lock("bob", &fx.docs, LockScope::Exclusive, LockDepth::Zero)
        .await
        .expect("a depth-0 lock on the folder does not cover its members");
    let err = fx
        .lock("bob", &fx.root, LockScope::Exclusive, LockDepth::Infinity)
        .await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::Locked);
}

#[tokio::test]
async fn locking_needs_write_access() {
    let fx = fixture().await;
    let target = found(&fx.file);
    let req = LockRequest {
        owner_info: None,
        scope: LockScope::Exclusive,
        depth: LockDepth::Zero,
        timeout: None,
    };
    let read_only = fx.world.principal(
        "bob",
        CredentialScope {
            read_only: true,
            root: None,
        },
    );
    let s = &fx.world.services;
    let err = lock(s, &read_only, &target, req.clone(), MAX).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::Forbidden);
    let err = lock(s, &fx.who("mallory"), &target, req, MAX).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::NotFound);
    assert_eq!(fx.locks().await, 0);
}

#[tokio::test]
async fn timeouts_default_to_and_stop_at_the_maximum() {
    let fx = fixture().await;
    let s = &fx.world.services;
    let req = LockRequest {
        owner_info: None,
        scope: LockScope::Shared,
        depth: LockDepth::Zero,
        timeout: None,
    };
    let held = lock(s, &fx.who("alice"), &found(&fx.file), req, MAX).await;
    assert_eq!(held.unwrap().expires_at, fx.world.clock.now() + MAX);
}

#[tokio::test]
async fn an_unmapped_url_becomes_an_empty_locked_file() {
    let fx = fixture().await;
    provision_keys(&fx.world).await;
    let s = &fx.world.services;
    let alice = fx.who("alice");
    let target = target::resolve(s, &alice, "/team/docs/new.txt")
        .await
        .unwrap();
    let DavTarget::Node(target) = target else {
        panic!("a node path");
    };
    let req = LockRequest {
        owner_info: None,
        scope: LockScope::Exclusive,
        depth: LockDepth::Zero,
        timeout: None,
    };
    let held = lock(s, &alice, &target, req.clone(), MAX).await.unwrap();
    let DavTarget::Node(Resolved::Found(created)) =
        target::resolve(s, &alice, "/team/docs/new.txt")
            .await
            .unwrap()
    else {
        panic!("the file exists now");
    };
    assert_eq!(created.id, held.node);
    assert_eq!(created.kind, NodeKind::File);
    let deeper = target::resolve(s, &alice, "/team/nope/new.txt")
        .await
        .unwrap();
    let DavTarget::Node(deeper) = deeper else {
        panic!("a node path");
    };
    let err = lock(s, &alice, &deeper, req, MAX).await.unwrap_err();
    assert_eq!(
        err.code(),
        ErrorCode::NotFound,
        "a missing folder on the way"
    );
}

#[tokio::test]
async fn the_bucket_list_and_unknown_buckets_resolve_to_no_node() {
    let fx = fixture().await;
    let s = &fx.world.services;
    let alice = fx.who("alice");
    assert_eq!(
        target::resolve(s, &alice, "/").await.unwrap(),
        DavTarget::Buckets
    );
    let err = target::resolve(s, &alice, "/nothing/a").await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let scoped = fx.world.principal(
        "alice",
        CredentialScope {
            read_only: false,
            root: Some(fx.docs.id),
        },
    );
    assert_eq!(
        target::resolve(s, &scoped, "/a.txt").await.unwrap(),
        DavTarget::Node(found(&fx.file))
    );
}

#[tokio::test]
async fn expired_locks_stop_counting() {
    let fx = fixture().await;
    let held = fx.exclusive("alice", &fx.file).await;
    assert!(
        fx.blocking("bob", &found(&fx.file), false, &[])
            .await
            .is_some()
    );
    fx.world.clock.advance(Duration::from_secs(61));
    assert!(
        fx.blocking("bob", &found(&fx.file), false, &[])
            .await
            .is_none()
    );
    fx.exclusive("bob", &fx.file).await;
    let stale = [held.token.to_string()];
    let s = &fx.world.services;
    let names = token_names_lock(s, &fx.who("alice"), &found(&fx.file), &stale).await;
    assert!(!names.unwrap(), "an expired token names no lock");
}

#[tokio::test]
async fn a_webdav_write_needs_the_owner_and_the_token() {
    let fx = fixture().await;
    let held = fx.exclusive("alice", &fx.file).await;
    let target = found(&fx.file);
    assert!(
        fx.blocking("alice", &target, false, &[]).await.is_some(),
        "no token"
    );
    assert!(
        fx.blocking("alice", &target, false, &[&held])
            .await
            .is_none()
    );
    assert!(
        fx.blocking("bob", &target, false, &[&held]).await.is_some(),
        "a token presented by someone else"
    );
}

#[tokio::test]
async fn a_folders_depth_0_lock_guards_its_membership_only() {
    let fx = fixture().await;
    fx.exclusive("alice", &fx.docs).await;
    let s = &fx.world.services;
    let bob = fx.who("bob");
    let DavTarget::Node(new) = target::resolve(s, &bob, "/team/docs/b.txt").await.unwrap() else {
        panic!("a node path");
    };
    assert!(
        fx.blocking("bob", &new, false, &[]).await.is_some(),
        "a new member"
    );
    let member = found(&fx.file);
    assert!(
        fx.blocking("bob", &member, true, &[]).await.is_some(),
        "removing one"
    );
    assert!(
        fx.blocking("bob", &member, false, &[]).await.is_none(),
        "a member's content"
    );
}

#[tokio::test]
async fn a_lock_inside_a_folder_blocks_deep_writes_to_it() {
    let fx = fixture().await;
    let held = fx.exclusive("alice", &fx.file).await;
    let folder = found(&fx.docs);
    assert!(fx.blocking("bob", &folder, false, &[]).await.is_none());
    assert!(fx.blocking("bob", &folder, true, &[]).await.is_some());
    assert!(
        fx.blocking("alice", &folder, true, &[&held])
            .await
            .is_none()
    );
}

#[tokio::test]
async fn only_the_owner_unlocks_and_a_foreign_unlock_is_403() {
    let fx = fixture().await;
    let held = fx.exclusive("alice", &fx.file).await;
    let s = &fx.world.services;
    let target = found(&fx.file);
    let token = held.token.to_string();
    let err = unlock(s, &fx.who("bob"), &target, &token)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    assert_eq!(fx.locks().await, 1, "the lock stays");
    let err = unlock(s, &fx.who("mallory"), &target, &token).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::NotFound, "unreadable");
    let other = "urn:uuid:00000000-0000-0000-0000-000000000099";
    for bad in [other, "garbage"] {
        assert!(!unlock(s, &fx.who("alice"), &target, bad).await.unwrap());
    }
    assert!(unlock(s, &fx.who("alice"), &target, &token).await.unwrap());
    assert_eq!(fx.locks().await, 0);
}

#[tokio::test]
async fn a_lock_on_a_folder_is_unlocked_through_a_member() {
    let fx = fixture().await;
    let held = fx
        .lock("alice", &fx.docs, LockScope::Exclusive, LockDepth::Infinity)
        .await
        .unwrap();
    let s = &fx.world.services;
    let token = held.token.to_string();
    assert!(
        unlock(s, &fx.who("alice"), &found(&fx.file), &token)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn refresh_extends_only_the_owners_lock() {
    let fx = fixture().await;
    let held = fx.exclusive("alice", &fx.file).await;
    let s = &fx.world.services;
    let target = found(&fx.file);
    let token = held.token.to_string();
    fx.world.clock.advance(Duration::from_secs(30));
    let asked = Some(Duration::from_secs(120));
    let none = refresh(s, &fx.who("bob"), &target, &token, asked, MAX).await;
    assert!(none.unwrap().is_none());
    let renewed = refresh(s, &fx.who("alice"), &target, &token, asked, MAX).await;
    let renewed = renewed.unwrap().unwrap();
    assert_eq!(
        renewed.expires_at,
        fx.world.clock.now() + Duration::from_secs(120)
    );
    let stored = fx.world.uow.state().await.dav_locks.locks;
    assert_eq!(
        stored.values().next().unwrap().expires_at,
        renewed.expires_at
    );
    fx.world.clock.advance(Duration::from_secs(121));
    let gone = refresh(s, &fx.who("alice"), &target, &token, asked, MAX).await;
    assert!(gone.unwrap().is_none(), "an expired lock is not refreshed");
}

#[tokio::test]
async fn discovery_names_how_far_up_each_lock_was_taken() {
    let fx = fixture().await;
    fx.lock("alice", &fx.root, LockScope::Shared, LockDepth::Infinity)
        .await
        .unwrap();
    fx.lock("bob", &fx.file, LockScope::Shared, LockDepth::Zero)
        .await
        .unwrap();
    let s = &fx.world.services;
    let mut found_locks = discover(s, &fx.who("bob"), &found(&fx.file)).await.unwrap();
    found_locks.sort_by_key(|d| d.levels_up);
    let levels: Vec<usize> = found_locks.iter().map(|d| d.levels_up).collect();
    assert_eq!(levels, [0, 2]);
    let err = discover(s, &fx.who("mallory"), &found(&fx.file)).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn release_drops_the_callers_locks_at_and_below_a_node() {
    let fx = fixture().await;
    fx.lock("alice", &fx.docs, LockScope::Shared, LockDepth::Zero)
        .await
        .unwrap();
    fx.lock("alice", &fx.file, LockScope::Shared, LockDepth::Zero)
        .await
        .unwrap();
    fx.lock("bob", &fx.file, LockScope::Shared, LockDepth::Zero)
        .await
        .unwrap();
    release(&fx.world.services, &fx.who("alice"), fx.docs.id)
        .await
        .unwrap();
    let left = fx.world.uow.state().await.dav_locks.locks;
    let owners: Vec<&str> = left.values().map(|l| l.owner.as_str()).collect();
    assert_eq!(owners, ["bob"]);
}
