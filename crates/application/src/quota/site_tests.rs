//! Accounting at the use cases (tasks 2.3 to 2.5, 2.7): who each insert site charges, what a
//! refusal leaves behind, reservations, the fast checks, and the operations a full tenant may
//! still run.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use rustdrive_domain::{DriveRole, Node, NodeId, SubjectId, TenantId, UploadState, UploadTarget};

use super::tests::support::{cap, limit, stored_sum, tenant_bytes, user_bytes};
use crate::context::RequestContext;
use crate::error::ErrorCode;
use crate::fakes::{FakeSingletonLock, FakeWorld};
use crate::jobs::SingletonTask;
use crate::ports::page::PageRequest;
use crate::ports::tree_repo::ChildQuery;
use crate::ports::{BlobStore, SingletonLock};
use crate::usecases::tree::{
    self, CopyNode, CreateFolder, ListChildren, UpdateNode, copy_node, update_node,
};
use crate::usecases::upload::testing::{provision_keys, upload_bytes, upload_to};
use crate::usecases::upload::{
    self, CreateUpload, SimpleUpload, UploadExpiry, create_upload, simple_upload_declared,
    target_from, terminate_upload,
};
use crate::usecases::versions::{self, VersionRef};

/// A shared drive organized by alice, where bob is a member.
struct Env {
    world: FakeWorld,
    root: Node,
}

async fn env() -> Env {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    let (drive, root) = world.shared_drive("Team", "alice").await;
    world.add_member(drive.id, "bob", DriveRole::Member).await;
    Env { world, root }
}

impl Env {
    fn tenant(&self) -> TenantId {
        self.world.tenant()
    }

    fn ctx(&self, who: &str) -> RequestContext {
        self.world.ctx(who)
    }

    async fn upload(&self, who: &str, name: &str, data: &[u8]) -> upload::Uploaded {
        upload_bytes(&self.world, &self.ctx(who), self.root.id, name, data).await
    }

    /// A new version of `file` by `who`.
    async fn new_version(&self, who: &str, file: NodeId, data: &[u8]) -> upload::Uploaded {
        let target = target_from(None, None, Some(file)).unwrap();
        upload_to(&self.world, &self.ctx(who), target, data).await
    }

    /// The counters equal the stored versions and the open sessions' lengths.
    async fn assert_exact(&self) {
        let (logical, reserved) = tenant_bytes(&self.world, self.tenant()).await;
        assert_eq!(logical, stored_sum(&self.world, self.tenant()).await);
        let state = self.world.uow.state().await;
        let open: u64 = state
            .uploads
            .uploads
            .values()
            .filter(|u| matches!(u.state, UploadState::Active | UploadState::Committing))
            .map(|u| u.length)
            .sum();
        assert_eq!(reserved, open);
    }
}

fn new_file(parent: NodeId, name: &str) -> UploadTarget {
    target_from(Some(parent), Some(name.into()), None).unwrap()
}

fn body(data: &[u8]) -> crate::ports::blob_store::ByteStream {
    let piece = Bytes::copy_from_slice(data);
    Box::pin(futures::stream::iter([Ok(piece)]))
}

#[tokio::test]
async fn an_upload_counts_against_its_uploader() {
    let env = env().await;
    env.upload("bob", "a", b"0123456789").await;
    assert_eq!(tenant_bytes(&env.world, env.tenant()).await, (10, 0));
    assert_eq!(user_bytes(&env.world, env.tenant(), "bob").await, (10, 0));
    assert_eq!(user_bytes(&env.world, env.tenant(), "alice").await, (0, 0));
    env.assert_exact().await;
}

#[tokio::test]
async fn a_refused_upload_leaves_no_node_version_event_or_reference() {
    let env = env().await;
    limit(&env.world, env.tenant(), 5).await;
    let before = env.world.uow.state().await;
    let cmd = SimpleUpload {
        target: new_file(env.root.id, "big"),
        mime_type: "text/plain".into(),
        body: body(b"0123456789"),
    };
    let err = upload::simple_upload(&env.world.services, &env.ctx("bob"), cmd)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::QuotaExceeded);
    let after = env.world.uow.state().await;
    assert_eq!(after.tree.nodes.len(), before.tree.nodes.len());
    assert_eq!(after.versions.versions.len(), 0);
    assert_eq!(after.events.events.len(), before.events.events.len());
    assert!(after.blobs.blobs.values().all(|b| b.refcount == 0));
    assert_eq!(tenant_bytes(&env.world, env.tenant()).await, (0, 0));
}

#[tokio::test]
async fn a_cap_refuses_its_user_and_not_the_others() {
    let env = env().await;
    limit(&env.world, env.tenant(), 1_000).await;
    cap(&env.world, env.tenant(), "bob", 4).await;
    let cmd = SimpleUpload {
        target: new_file(env.root.id, "b"),
        mime_type: "text/plain".into(),
        body: body(b"12345"),
    };
    let err = upload::simple_upload(&env.world.services, &env.ctx("bob"), cmd)
        .await
        .unwrap_err();
    let refusal = err.quota_refusal().unwrap();
    assert_eq!(refusal.scope, rustdrive_domain::QuotaScope::User);
    env.upload("alice", "a", b"12345").await;
}

#[tokio::test]
async fn a_copy_counts_against_the_copier_and_a_refused_one_copies_nothing() {
    let env = env().await;
    let folder = tree::create_folder(
        &env.world.services,
        &env.ctx("alice"),
        CreateFolder {
            parent: env.root.id,
            name: "docs".into(),
        },
    )
    .await
    .unwrap();
    for name in ["a", "b"] {
        upload_bytes(&env.world, &env.ctx("alice"), folder.id, name, b"12345").await;
    }
    let copy = |name: &str| CopyNode {
        source: folder.id,
        parent: Some(env.root.id),
        name: Some(name.into()),
    };
    copy_node(&env.world.services, &env.ctx("bob"), copy("docs 2"))
        .await
        .unwrap();
    assert_eq!(user_bytes(&env.world, env.tenant(), "bob").await, (10, 0));
    assert_eq!(user_bytes(&env.world, env.tenant(), "alice").await, (10, 0));
    env.assert_exact().await;

    limit(&env.world, env.tenant(), 25).await;
    let nodes = env.world.uow.state().await.tree.nodes.len();
    let err = copy_node(&env.world.services, &env.ctx("bob"), copy("docs 3"))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::QuotaExceeded);
    assert_eq!(
        err.quota_refusal().unwrap().required_bytes,
        10,
        "the subtree's total"
    );
    assert_eq!(env.world.uow.state().await.tree.nodes.len(), nodes);
    env.assert_exact().await;
}

#[tokio::test]
async fn a_restore_counts_against_the_restorer() {
    let env = env().await;
    let first = env.upload("alice", "a", b"one").await;
    env.new_version("alice", first.node.id, b"two!").await;
    let target = VersionRef {
        file: first.node.id,
        version: first.version.id,
    };
    versions::restore_version(&env.world.services, &env.ctx("bob"), target)
        .await
        .unwrap();
    assert_eq!(user_bytes(&env.world, env.tenant(), "bob").await, (3, 0));
    env.assert_exact().await;

    limit(&env.world, env.tenant(), 11).await;
    let err = versions::restore_version(&env.world.services, &env.ctx("bob"), target)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::QuotaExceeded);
    env.assert_exact().await;
}

#[tokio::test]
async fn deletes_release_what_their_versions_counted() {
    let env = env().await;
    let a = env.upload("alice", "a", b"one").await;
    env.new_version("bob", a.node.id, b"two!").await;
    let old = VersionRef {
        file: a.node.id,
        version: a.version.id,
    };
    versions::delete_version(&env.world.services, &env.ctx("alice"), old)
        .await
        .unwrap();
    assert_eq!(user_bytes(&env.world, env.tenant(), "alice").await, (0, 0));
    assert_eq!(user_bytes(&env.world, env.tenant(), "bob").await, (4, 0));
    tree::delete_node(&env.world.services, &env.ctx("alice"), a.node.id)
        .await
        .unwrap();
    assert_eq!(tenant_bytes(&env.world, env.tenant()).await, (0, 0));
    assert_eq!(user_bytes(&env.world, env.tenant(), "bob").await, (0, 0));
    env.assert_exact().await;
}

#[tokio::test]
async fn a_resumable_upload_reserves_its_length_until_it_ends() {
    let env = env().await;
    limit(&env.world, env.tenant(), 100).await;
    let s = &env.world.services;
    let create = |name: &str, length: u64| CreateUpload {
        target: new_file(env.root.id, name),
        length,
        mime_type: "text/plain".into(),
    };
    let up = create_upload(s, &env.ctx("bob"), create("a", 60))
        .await
        .unwrap();
    assert_eq!(tenant_bytes(&env.world, env.tenant()).await, (0, 60));
    assert_eq!(user_bytes(&env.world, env.tenant(), "bob").await, (0, 60));

    let uploads = env.world.uow.state().await.uploads.uploads.len();
    let err = create_upload(s, &env.ctx("alice"), create("b", 41))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::QuotaExceeded);
    assert_eq!(
        env.world.uow.state().await.uploads.uploads.len(),
        uploads,
        "no row"
    );

    terminate_upload(s, &env.ctx("bob"), up.id).await.unwrap();
    assert_eq!(tenant_bytes(&env.world, env.tenant()).await, (0, 0));
    env.assert_exact().await;
}

#[tokio::test]
async fn a_reserved_upload_commits_after_the_limit_was_lowered() {
    let env = env().await;
    limit(&env.world, env.tenant(), 100).await;
    let s = &env.world.services;
    let data = b"0123456789";
    let cmd = CreateUpload {
        target: new_file(env.root.id, "a"),
        length: data.len() as u64,
        mime_type: "text/plain".into(),
    };
    let up = create_upload(s, &env.ctx("bob"), cmd).await.unwrap();
    limit(&env.world, env.tenant(), 1).await;
    let chunk = upload::Chunk {
        upload: up.id,
        offset: 0,
        len: data.len() as u64,
        body: body(data),
    };
    let done = upload::append_chunk(s, &env.ctx("bob"), chunk)
        .await
        .unwrap();
    assert!(done.file.is_some(), "committed");
    assert_eq!(tenant_bytes(&env.world, env.tenant()).await, (10, 0));
    assert_eq!(user_bytes(&env.world, env.tenant(), "bob").await, (10, 0));
    env.assert_exact().await;
}

#[tokio::test]
async fn the_expiry_releases_an_abandoned_reservation() {
    const FOUR_GB: u64 = 4_000_000_000;
    let env = env().await;
    let s = &env.world.services;
    let cmd = CreateUpload {
        target: new_file(env.root.id, "big"),
        length: FOUR_GB,
        mime_type: "application/octet-stream".into(),
    };
    create_upload(s, &env.ctx("bob"), cmd).await.unwrap();
    assert_eq!(tenant_bytes(&env.world, env.tenant()).await, (0, FOUR_GB));
    env.world
        .clock
        .advance(s.settings.upload_expiry + Duration::from_secs(1));
    let blobs: Arc<dyn BlobStore> = env.world.blobs.clone();
    let task = UploadExpiry::new(env.world.uow.clone(), blobs, env.world.clock.clone());
    let lock = FakeSingletonLock::default();
    let mut guard = lock.try_acquire(task.name()).await.unwrap().unwrap();
    task.tick(guard.as_mut()).await.unwrap();
    assert_eq!(tenant_bytes(&env.world, env.tenant()).await, (0, 0));
    assert_eq!(user_bytes(&env.world, env.tenant(), "bob").await, (0, 0));
}

/// A body that counts the bytes read from it.
fn counting(data: &'static [u8], read: Arc<AtomicUsize>) -> crate::ports::blob_store::ByteStream {
    let stream = futures::stream::iter([data]).map(move |piece| {
        read.fetch_add(piece.len(), Ordering::SeqCst);
        Ok(Bytes::from_static(piece))
    });
    Box::pin(stream)
}

#[tokio::test]
async fn a_declared_length_past_the_limit_is_refused_before_the_body_is_read() {
    let env = env().await;
    limit(&env.world, env.tenant(), 5).await;
    let read = Arc::new(AtomicUsize::new(0));
    let cmd = SimpleUpload {
        target: new_file(env.root.id, "a"),
        mime_type: "text/plain".into(),
        body: counting(b"0123456789", read.clone()),
    };
    let err = simple_upload_declared(&env.world.services, &env.ctx("bob"), cmd, Some(10))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::QuotaExceeded);
    assert_eq!(read.load(Ordering::SeqCst), 0, "no body byte read");

    let cmd = SimpleUpload {
        target: new_file(env.root.id, "a"),
        mime_type: "text/plain".into(),
        body: counting(b"01234", read.clone()),
    };
    simple_upload_declared(&env.world.services, &env.ctx("bob"), cmd, Some(5))
        .await
        .unwrap();
    assert_eq!(read.load(Ordering::SeqCst), 5);
}

#[tokio::test]
async fn a_full_tenant_still_reads_moves_renames_shares_deletes_and_restores() {
    let env = env().await;
    let s = &env.world.services;
    let alice = env.ctx("alice");
    let a = env.upload("alice", "a", b"12345").await;
    let b = env.upload("alice", "b", b"67890").await;
    let folder = tree::create_folder(
        s,
        &alice,
        CreateFolder {
            parent: env.root.id,
            name: "f".into(),
        },
    )
    .await
    .unwrap();
    limit(&env.world, env.tenant(), 10).await;

    // Download and listing.
    let content = crate::usecases::download::locate(s, &alice, a.node.id, None)
        .await
        .unwrap();
    crate::usecases::download::open(s, &content, None)
        .await
        .unwrap();
    let list = ListChildren {
        parent: env.root.id,
        query: ChildQuery::default(),
        page: PageRequest::first(10),
    };
    tree::list_children(s, &alice, list).await.unwrap();
    // Rename and move.
    let mut rename = UpdateNode::new(a.node.id);
    rename.name = Some("a2".into());
    update_node(s, &alice, rename, |_| Ok(())).await.unwrap();
    let mut mv = UpdateNode::new(a.node.id);
    mv.parent = Some(folder.id);
    update_node(s, &alice, mv, |_| Ok(())).await.unwrap();
    // Share and link.
    env.world.join("bob").await;
    let grant = crate::usecases::sharing::grants::NewGrant {
        node: folder.id,
        subject: rustdrive_domain::Subject::User(SubjectId::new("bob")),
        role: rustdrive_domain::ShareRole::Viewer,
    };
    crate::usecases::sharing::grants::grant(s, &alice, grant)
        .await
        .unwrap();
    let link = crate::usecases::links::CreateLink {
        node: folder.id,
        role: rustdrive_domain::LinkRole::View,
        expires_at: None,
        password: None,
        max_downloads: None,
    };
    crate::usecases::links::create_link(s, &alice, link)
        .await
        .unwrap();
    // Metadata.
    let write = crate::usecases::metadata::WriteMetadata {
        node: a.node.id,
        namespace: "app.notes".into(),
        writer: rustdrive_domain::MetadataWriter::User,
        change: crate::usecases::metadata::Change::Replace(serde_json::json!({"k": 1})),
    };
    crate::usecases::metadata::write_metadata(s, &alice, write, |_| Ok(()))
        .await
        .unwrap();
    // Trash, restore, delete for good, empty the trash.
    tree::trash_node(s, &alice, a.node.id).await.unwrap();
    tree::restore_node(s, &alice, a.node.id).await.unwrap();
    tree::trash_node(s, &alice, b.node.id).await.unwrap();
    tree::empty_trash(s, &alice, env.root.drive).await.unwrap();
    tree::delete_node(s, &alice, a.node.id).await.unwrap();
    assert_eq!(tenant_bytes(&env.world, env.tenant()).await, (0, 0));
    env.assert_exact().await;
}

/// Task 2.6: emptying the trash from 96 % to 60 % writes `quota.cleared` in its transaction.
#[tokio::test]
async fn emptying_the_trash_from_96_to_60_percent_clears() {
    use super::tests::support::level_events;
    use rustdrive_domain::EventKind;

    let env = env().await;
    limit(&env.world, env.tenant(), 100).await;
    env.upload("alice", "keep", &[1; 60]).await;
    let gone = env.upload("alice", "gone", &[2; 36]).await;
    let s = &env.world.services;
    let alice = env.ctx("alice");
    tree::trash_node(s, &alice, gone.node.id).await.unwrap();
    assert_eq!(tenant_bytes(&env.world, env.tenant()).await.0, 96);
    tree::empty_trash(s, &alice, env.root.drive).await.unwrap();
    assert_eq!(tenant_bytes(&env.world, env.tenant()).await.0, 60);
    assert_eq!(
        level_events(&env.world).await,
        vec![EventKind::QuotaWarning, EventKind::QuotaCleared]
    );
    env.assert_exact().await;
}
