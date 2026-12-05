//! Seeds files with real encrypted content into a [`FakeWorld`] (feature `fakes`), for the
//! download tests here and in the HTTP crate.

use bytes::Bytes;
use rustdrive_domain::{
    BlobId, DepthLimit, KekState, KekVersion, NewNode, Node, NodeKind, NodeName, SubjectId,
    TenantKek, Version, VersionId,
};

use crate::content::{Header, Layout, WriteKeys, encrypt_to_staging};
use crate::fakes::FakeWorld;
use crate::ports::kms::{KeyMaterial, KmsKeyId};
use crate::ports::{BlobStore, Clock, IdGen, Kms};
use crate::uow::UnitOfWork;

/// A seeded file and its versions, oldest first. The last one is current.
#[derive(Debug, Clone)]
pub struct SeededFile {
    pub node: Node,
    pub versions: Vec<Version>,
}

impl SeededFile {
    pub fn current(&self) -> &Version {
        self.versions
            .last()
            .unwrap_or_else(|| unreachable!("seeded with a version"))
    }
}

/// Seeds file `name` under `parent` with one version per entry of `contents`, encrypted with
/// `segment_size`-byte segments (small sizes make multi-segment content small).
///
/// # Panics
///
/// On any failure: test code.
pub async fn seed_file(
    world: &FakeWorld,
    parent: &Node,
    name: &str,
    contents: &[&[u8]],
    segment_size: u32,
) -> SeededFile {
    provision_keys(world).await;
    let at = world.clock.now();
    let new = NewNode {
        id: rustdrive_domain::NodeId::from_uuid(world.ids.next()),
        kind: NodeKind::File,
        name: NodeName::parse(name).expect("valid name"),
        created_by: SubjectId::new("seed"),
        at,
    };
    let mut node = Node::child_of(parent, new, DepthLimit::DEFAULT).expect("parent is a folder");
    let mut versions = Vec::new();
    for (i, data) in contents.iter().enumerate() {
        let number = u32::try_from(i + 1).expect("few versions");
        versions.push(seed_version(world, &node, number, data, segment_size).await);
    }
    let current = versions.last().expect("at least one version");
    node.current_version = Some(current.id);
    node.size = current.size;
    node.mime_type = Some(current.mime_type.clone());
    let mut tx = world.uow.begin().await.expect("begin");
    tx.tree().insert(&node).await.expect("insert node");
    tx.commit().await.expect("commit");
    SeededFile { node, versions }
}

async fn seed_version(
    world: &FakeWorld,
    node: &Node,
    number: u32,
    data: &[u8],
    segment_size: u32,
) -> Version {
    let keys = write_keys(world).await;
    let dek = WriteKeys::random_dek().expect("dek");
    let key = keys.random_object_key().expect("object key");
    let header = keys
        .header()
        .expect("header")
        .with_segment_size(segment_size)
        .expect("segment size");
    let body = Box::pin(futures::stream::iter([Ok(Bytes::copy_from_slice(data))]));
    let staged = encrypt_to_staging(
        world.blobs.clone(),
        key.clone(),
        &dek,
        header,
        body,
        u64::MAX,
    )
    .await
    .expect("encrypt");
    let at = world.clock.now();
    let blob_id = BlobId::from_uuid(world.ids.next());
    let blob = keys.blob(
        blob_id,
        &staged,
        key,
        keys.wrap_dek(&dek).expect("wrap"),
        None,
        at,
    );
    let version = Version {
        id: VersionId::from_uuid(world.ids.next()),
        tenant: world.tenant(),
        node: node.id,
        number,
        blob: blob_id,
        size: data.len() as u64,
        mime_type: "text/plain".into(),
        label: None,
        keep_forever: false,
        created_by: SubjectId::new("seed"),
        created_at: at,
    };
    let mut tx = world.uow.begin().await.expect("begin");
    let blob = tx.blobs().insert_or_get(&blob).await.expect("insert blob");
    tx.blobs()
        .add_refs(world.tenant(), blob.id, 1)
        .await
        .expect("add ref");
    tx.versions()
        .insert(&version)
        .await
        .expect("insert version");
    tx.commit().await.expect("commit");
    version
}

async fn write_keys(world: &FakeWorld) -> WriteKeys {
    let mut tx = world.uow.begin().await.expect("begin");
    world
        .services
        .keys
        .for_writing(tx.tenants(), world.tenant())
        .await
        .expect("write keys")
}

/// Gives the seeded tenant secrets and a KEK the fake KMS can unwrap (once).
///
/// # Panics
///
/// On any failure: test code.
pub async fn provision_keys(world: &FakeWorld) {
    let tenant = world.tenant();
    let mut tx = world.uow.begin().await.expect("begin");
    if tx
        .tenants()
        .active_kek(tenant)
        .await
        .expect("kek")
        .is_some()
    {
        return;
    }
    let mut row = tx
        .tenants()
        .get(tenant)
        .await
        .expect("get")
        .expect("seeded");
    let master = KmsKeyId(row.kms_key_id.clone());
    row.convergence_secret_wrapped = wrap(world, &master, 0x11).await;
    row.locator_secret_wrapped = wrap(world, &master, 0x22).await;
    row.object_secret_wrapped = wrap(world, &master, 0x33).await;
    let kek = TenantKek {
        tenant,
        version: KekVersion(1),
        wrapped: Some(wrap(world, &master, 0x44).await),
        kms_key_id: row.kms_key_id.clone(),
        state: KekState::Active,
        created_at: world.clock.now(),
    };
    tx.tenants().insert_kek(&kek).await.expect("insert kek");
    tx.commit().await.expect("commit");
    world
        .uow
        .shared_state()
        .lock()
        .await
        .tenants
        .tenants
        .insert(tenant, row);
}

async fn wrap(world: &FakeWorld, master: &KmsKeyId, fill: u8) -> Vec<u8> {
    world
        .kms
        .wrap(master, &KeyMaterial::new(vec![fill; 32]))
        .await
        .expect("wrap")
}

/// Flips one bit inside segment `index` of `version`'s stored ciphertext.
///
/// # Panics
///
/// When the object or the segment does not exist.
pub async fn corrupt_segment(world: &FakeWorld, version: &Version, index: u64) {
    let state = world.uow.state().await;
    let blob = &state.blobs.blobs[&version.blob];
    let mut bytes = world
        .blobs
        .object(&blob.object_key)
        .expect("stored object")
        .to_vec();
    let header = Header::decode(&bytes).expect("header");
    let segment = Layout::of(&header)
        .segment_range(index, blob.size)
        .expect("segment");
    let middle = usize::try_from(segment.start.midpoint(segment.end)).expect("small object");
    bytes[middle] ^= 0x01;
    let len = bytes.len() as u64;
    let body = Box::pin(futures::stream::iter([Ok(Bytes::from(bytes))]));
    world
        .blobs
        .put(&blob.object_key, body, len)
        .await
        .expect("overwrite");
}
