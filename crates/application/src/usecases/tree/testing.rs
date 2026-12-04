//! Seeding helpers for the tree use cases' tests.

use rustdrive_domain::{
    Blob, BlobId, BlobState, Cipher, KekVersion, NewNode, Node, NodeId, NodeKind, NodeName,
    SubjectId, Version, VersionId,
};

use super::{CreateFolder, create_folder};
use crate::fakes::FakeWorld;
use crate::ports::{Clock, IdGen};
use crate::uow::UnitOfWork;

/// Creates folder `name` in `parent` as `who`.
pub(super) async fn folder(world: &FakeWorld, who: &str, parent: NodeId, name: &str) -> Node {
    let cmd = CreateFolder {
        parent,
        name: name.to_owned(),
    };
    create_folder(&world.services, &world.ctx(who), cmd)
        .await
        .unwrap()
}

/// Seeds file `name` of `size` bytes in `parent`: a node, its first version and a blob with one
/// reference. Returns the file and its blob.
pub(super) async fn file(
    world: &FakeWorld,
    parent: &Node,
    name: &str,
    size: u64,
) -> (Node, BlobId) {
    let now = world.clock.now();
    let blob = Blob {
        id: BlobId::from_uuid(world.ids.next()),
        tenant: parent.tenant,
        locator: None,
        object_key: format!("objects/{name}"),
        size,
        refcount: 1,
        wrapped_dek: Some(vec![7; 40]),
        kek_version: KekVersion::FIRST,
        cipher: Cipher::default(),
        segment_size: 65_536,
        confidential: false,
        state: BlobState::Active,
        created_at: now,
    };
    let new = NewNode {
        id: NodeId::from_uuid(world.ids.next()),
        kind: NodeKind::File,
        name: NodeName::parse(name).unwrap(),
        created_by: SubjectId::new("alice"),
        at: now,
    };
    let mut node = Node::child_of(parent, new, world.services.settings.max_depth).unwrap();
    let version = Version {
        id: VersionId::from_uuid(world.ids.next()),
        tenant: parent.tenant,
        node: node.id,
        number: 1,
        blob: blob.id,
        size,
        mime_type: "application/pdf".into(),
        label: None,
        keep_forever: false,
        created_by: SubjectId::new("alice"),
        created_at: now,
    };
    node.size = size;
    node.mime_type = Some(version.mime_type.clone());
    node.current_version = Some(version.id);
    let mut tx = world.uow.begin().await.unwrap();
    tx.blobs().insert_or_get(&blob).await.unwrap();
    tx.tree().insert(&node).await.unwrap();
    tx.versions().insert(&version).await.unwrap();
    tx.commit().await.unwrap();
    (node, blob.id)
}

/// The blob's reference count.
pub(super) async fn refcount(world: &FakeWorld, blob: BlobId) -> u64 {
    world.uow.state().await.blobs.blobs[&blob].refcount
}

/// The committed node.
pub(super) async fn stored(world: &FakeWorld, id: NodeId) -> Option<Node> {
    world.uow.state().await.tree.nodes.get(&id).cloned()
}
