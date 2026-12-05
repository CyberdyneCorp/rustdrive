//! Every write use case of decision C14 against a lock held by someone else (423 `locked`,
//! nothing changed) and by the writer (the write goes through).

use rustdrive_domain::{
    DavLock, LockDepth, LockScope, LockToken, MetadataWriter, Node, NodeId, NodeName, Protocol,
    SubjectId, UploadTarget, VersionId,
};
use serde_json::json;
use time::Duration;

use crate::error::{AppError, ErrorCode};
use crate::fakes::FakeWorld;
use crate::ports::{Clock, IdGen};
use crate::uow::UnitOfWork;
use crate::usecases::metadata::{Change, WriteMetadata, write_metadata};
use crate::usecases::tree::{
    CopyNode, CreateFolder, UpdateNode, copy_node, create_folder, delete_node, trash_node,
    update_node,
};
use crate::usecases::upload::testing::{provision_keys, upload_bytes, upload_to};
use crate::usecases::upload::{SimpleUpload, simple_upload};
use crate::usecases::versions::{VersionRef, restore_version};

/// Alice's drive: folders `f` (holding file `f/a.txt`, two versions) and `g`.
struct Fixture {
    world: FakeWorld,
    f: Node,
    g: Node,
    file: Node,
    first_version: VersionId,
}

async fn fixture() -> Fixture {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    let (_, root) = world.personal_drive("alice").await;
    let ctx = world.ctx("alice");
    let folder = |name: &str| CreateFolder {
        parent: root.id,
        name: name.to_owned(),
    };
    let f = create_folder(&world.services, &ctx, folder("f"))
        .await
        .unwrap();
    let g = create_folder(&world.services, &ctx, folder("g"))
        .await
        .unwrap();
    let first = upload_bytes(&world, &ctx, f.id, "a.txt", b"one").await;
    let target = UploadTarget::NewVersion {
        file: first.node.id,
    };
    let file = upload_to(&world, &ctx, target, b"two").await.node;
    Fixture {
        world,
        f,
        g,
        file,
        first_version: first.version.id,
    }
}

impl Fixture {
    /// A depth-0 lock on `node` held by `holder`.
    async fn lock(&self, node: NodeId, holder: &str) {
        let lock = DavLock {
            tenant: self.world.tenant(),
            token: LockToken::new(self.world.ids.next()),
            node,
            owner: SubjectId::new(holder),
            owner_info: None,
            scope: LockScope::Exclusive,
            depth: LockDepth::Zero,
            expires_at: self.world.clock.now() + Duration::seconds(60),
        };
        let mut tx = self.world.uow.begin().await.unwrap();
        tx.dav_locks().insert(&lock).await.unwrap();
        tx.commit().await.unwrap();
    }
}

/// One write of decision C14.
#[derive(Debug, Clone, Copy)]
enum Write {
    Rename,
    MoveIntoLockedFolder,
    MoveOutOfLockedFolder,
    TrashFolderHoldingLockedFile,
    DeleteFolderHoldingLockedFile,
    UploadNewVersion,
    UploadNewFileIntoLockedFolder,
    RestoreVersion,
    DavProps,
    CreateFolderInLockedFolder,
    CopyIntoLockedFolder,
}

const WRITES: [Write; 11] = [
    Write::Rename,
    Write::MoveIntoLockedFolder,
    Write::MoveOutOfLockedFolder,
    Write::TrashFolderHoldingLockedFile,
    Write::DeleteFolderHoldingLockedFile,
    Write::UploadNewVersion,
    Write::UploadNewFileIntoLockedFolder,
    Write::RestoreVersion,
    Write::DavProps,
    Write::CreateFolderInLockedFolder,
    Write::CopyIntoLockedFolder,
];

fn edit(id: NodeId) -> UpdateNode {
    UpdateNode {
        id,
        name: None,
        parent: None,
        description: None,
        confidential: None,
        starred: None,
    }
}

impl Write {
    /// The node whose depth-0 lock must stop the write.
    fn locked(self, fx: &Fixture) -> NodeId {
        match self {
            Self::MoveIntoLockedFolder | Self::CopyIntoLockedFolder => fx.g.id,
            Self::MoveOutOfLockedFolder
            | Self::UploadNewFileIntoLockedFolder
            | Self::CreateFolderInLockedFolder => fx.f.id,
            _ => fx.file.id,
        }
    }

    /// Runs the write as alice.
    async fn run(self, fx: &Fixture) -> Result<(), AppError> {
        let s = &fx.world.services;
        let ctx = &fx.world.ctx("alice");
        let file = fx.file.id;
        match self {
            Self::Rename => {
                let cmd = UpdateNode {
                    name: Some("b.txt".into()),
                    ..edit(file)
                };
                update_node(s, ctx, cmd, |_| Ok(())).await.map(drop)
            }
            Self::MoveIntoLockedFolder | Self::MoveOutOfLockedFolder => {
                let cmd = UpdateNode {
                    parent: Some(fx.g.id),
                    ..edit(file)
                };
                update_node(s, ctx, cmd, |_| Ok(())).await.map(drop)
            }
            Self::TrashFolderHoldingLockedFile => trash_node(s, ctx, fx.f.id).await.map(drop),
            Self::DeleteFolderHoldingLockedFile => delete_node(s, ctx, fx.f.id).await,
            Self::UploadNewVersion => upload(fx, UploadTarget::NewVersion { file }).await,
            Self::UploadNewFileIntoLockedFolder => {
                let target = UploadTarget::NewFile {
                    parent: fx.f.id,
                    name: NodeName::parse("new.txt").unwrap(),
                };
                upload(fx, target).await
            }
            Self::RestoreVersion => {
                let target = VersionRef {
                    file,
                    version: fx.first_version,
                };
                restore_version(s, ctx, target).await.map(drop)
            }
            Self::DavProps => {
                let cmd = WriteMetadata {
                    node: file,
                    namespace: "dav.props".into(),
                    writer: MetadataWriter::Protocol(Protocol::Dav),
                    change: Change::Replace(json!({ "{urn:x}color": "red" })),
                };
                write_metadata(s, ctx, cmd, |_| Ok(())).await.map(drop)
            }
            Self::CreateFolderInLockedFolder => {
                let cmd = CreateFolder {
                    parent: fx.f.id,
                    name: "sub".into(),
                };
                create_folder(s, ctx, cmd).await.map(drop)
            }
            Self::CopyIntoLockedFolder => {
                let cmd = CopyNode {
                    source: file,
                    parent: Some(fx.g.id),
                    name: None,
                };
                copy_node(s, ctx, cmd).await.map(drop)
            }
        }
    }
}

async fn upload(fx: &Fixture, target: UploadTarget) -> Result<(), AppError> {
    let body = bytes::Bytes::from_static(b"three");
    let cmd = SimpleUpload {
        target,
        mime_type: "text/plain".into(),
        body: Box::pin(futures::stream::iter([Ok(body)])),
    };
    simple_upload(&fx.world.services, &fx.world.ctx("alice"), cmd)
        .await
        .map(drop)
}

#[tokio::test]
async fn every_write_is_423_under_another_users_lock_and_changes_nothing() {
    for write in WRITES {
        let fx = fixture().await;
        fx.lock(write.locked(&fx), "bob").await;
        let before = fx.world.uow.state().await;
        let err = write.run(&fx).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Locked, "{write:?}: {err}");
        let after = fx.world.uow.state().await;
        assert_eq!(after.tree.nodes, before.tree.nodes, "{write:?}");
        assert_eq!(
            after.versions.versions, before.versions.versions,
            "{write:?}"
        );
        assert_eq!(after.metadata.docs, before.metadata.docs, "{write:?}");
        assert_eq!(after.dav_locks.locks.len(), 1, "{write:?} dropped the lock");
    }
}

#[tokio::test]
async fn every_write_passes_for_the_lock_owner() {
    for write in WRITES {
        let fx = fixture().await;
        fx.lock(write.locked(&fx), "alice").await;
        write
            .run(&fx)
            .await
            .unwrap_or_else(|err| panic!("{write:?}: {err}"));
    }
}

#[tokio::test]
async fn editing_a_folders_description_ignores_locks_inside_it() {
    let fx = fixture().await;
    fx.lock(fx.file.id, "bob").await;
    let cmd = UpdateNode {
        description: Some("notes".into()),
        ..edit(fx.f.id)
    };
    let ctx = fx.world.ctx("alice");
    assert!(
        update_node(&fx.world.services, &ctx, cmd, |_| Ok(()))
            .await
            .is_ok()
    );
}
