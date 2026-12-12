//! Seeding helpers for the tree use cases' tests.

use rustdrive_domain::{
    Blob, BlobId, BlobState, Cipher, GroupId, KekVersion, NewNode, Node, NodeId, NodeKind,
    NodeName, ObjectRef, Relationship, RelationshipOp, ScopedSubject, ShareRole, Subject,
    SubjectId, Version, VersionId,
};

use super::{CreateFolder, create_folder};
use crate::fakes::FakeWorld;
use crate::ports::{Clock, IdGen, ShareEntry};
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

/// Grants `role` on `node` to user `who` as the sharing use cases do: a relationship in the
/// world's `ReBAC` graph (only `TestAuthz::Rebac` worlds read it) and a `share_index` row.
pub(super) async fn grant(world: &FakeWorld, node: &Node, role: ShareRole, who: &str) {
    let user = ScopedSubject::caller(world.tenant(), SubjectId::new(who));
    let grant = Relationship::grant(ObjectRef::node(node), role, &user).unwrap();
    world.graph.seed([grant]);
    let entry = ShareEntry {
        tenant: world.tenant(),
        subject: Subject::User(SubjectId::new(who)),
        node: node.id,
        role,
        shared_by: SubjectId::new("alice"),
        shared_at: world.clock.now(),
    };
    let mut tx = world.uow.begin().await.unwrap();
    tx.share_index().upsert(&entry).await.unwrap();
    tx.commit().await.unwrap();
}

/// A `share_index` row on `node` for a group nobody in the tests belongs to, without any
/// relationship: a candidate of every filtered listing that the graph denies.
pub(super) async fn share_with_group(world: &FakeWorld, node: &Node) {
    let entry = ShareEntry {
        tenant: world.tenant(),
        subject: Subject::Group(GroupId::from_uuid(uuid::Uuid::from_u128(0x6A))),
        node: node.id,
        role: ShareRole::Viewer,
        shared_by: SubjectId::new("alice"),
        shared_at: world.clock.now(),
    };
    let mut tx = world.uow.begin().await.unwrap();
    tx.share_index().upsert(&entry).await.unwrap();
    tx.commit().await.unwrap();
}

/// Seeds `count` empty folders named `c000`, `c001`, ... in `parent`, without events.
pub(super) async fn seed_children(world: &FakeWorld, parent: &Node, count: usize) -> Vec<Node> {
    let mut out = Vec::with_capacity(count);
    let mut tx = world.uow.begin().await.unwrap();
    for i in 0..count {
        let new = NewNode {
            id: NodeId::from_uuid(world.ids.next()),
            kind: NodeKind::Folder,
            name: NodeName::parse(format!("c{i:03}")).unwrap(),
            created_by: SubjectId::new("alice"),
            at: world.clock.now(),
        };
        let node = Node::child_of(parent, new, world.services.settings.max_depth).unwrap();
        tx.tree().insert(&node).await.unwrap();
        out.push(node);
    }
    tx.commit().await.unwrap();
    out
}

/// Quarantines `node` as a file-request upload waiting for its scan (decision B9).
pub(super) async fn quarantine(world: &FakeWorld, node: &Node) {
    let mut tx = world.uow.begin().await.unwrap();
    tx.tree().quarantine(node.tenant, node.id).await.unwrap();
    tx.commit().await.unwrap();
}

/// Seeds folder `big` in `parent` as alice, holding folders `a` and `b` with three files each:
/// nine nodes; returns it with the files' six blobs (one reference each).
pub(super) async fn big_folder(world: &FakeWorld, parent: NodeId) -> (Node, Vec<BlobId>) {
    let big = folder(world, "alice", parent, "big").await;
    let mut blobs = Vec::new();
    for name in ["a", "b"] {
        let sub = folder(world, "alice", big.id, name).await;
        for i in 0..3 {
            let (_, blob) = file(world, &sub, &format!("{name}{i}.pdf"), 1).await;
            blobs.push(blob);
        }
    }
    (big, blobs)
}

/// The number of nodes stored.
pub(super) async fn node_count(world: &FakeWorld) -> usize {
    world.uow.state().await.tree.nodes.len()
}

/// What a delete in parts leaves after every committed part: no node without its parent,
/// every blob's reference count equal to the versions that use it, and one `parent`
/// relationship delete enqueued per node deleted since `before` nodes were stored (moves,
/// which delete and write, are not counted).
pub(super) async fn assert_consistent(world: &FakeWorld, before: usize) {
    let state = world.uow.state().await;
    let nodes = &state.tree.nodes;
    for node in nodes.values() {
        if let Some(parent) = node.parent {
            assert!(nodes.contains_key(&parent), "{} lost its parent", node.name);
        }
    }
    for (id, blob) in &state.blobs.blobs {
        let refs = state.versions.versions.values().filter(|v| v.blob == *id);
        assert_eq!(blob.refcount, refs.count() as u64, "refcount of {id:?}");
    }
    let deletes: usize = state
        .outbox
        .entries
        .values()
        .map(|e| e.batch.ops())
        .filter(|ops| ops.iter().all(|op| matches!(op, RelationshipOp::Delete(_))))
        .map(<[RelationshipOp]>::len)
        .sum();
    assert_eq!(deletes, before - nodes.len(), "a parent delete per node");
}
