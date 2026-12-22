//! Test support for uploads over the fakes (feature `fakes`).

use bytes::Bytes;
use rustdrive_domain::{
    Drive, DriveId, DriveKind, KekState, KekVersion, NewNode, Node, NodeId, NodeKind, NodeName,
    SubjectId, TenantId, TenantKek, UploadTarget,
};
use uuid::Uuid;

use super::{SimpleUpload, Uploaded, simple_upload, target_from};
use crate::context::RequestContext;
use crate::fakes::{FakeKms, FakeWorld, test_tenant};
use crate::ports::kms::{KeyMaterial, KmsKeyId};
use crate::ports::{Clock, Kms};

/// Gives the seeded tenant of `world` key material the fake KMS can unwrap (its seeded
/// secrets are placeholders) and an active KEK, so content can be written and read.
pub async fn provision_keys(world: &FakeWorld) {
    provision_tenant_keys(world, world.tenant()).await;
}

/// Like [`provision_keys`] for any tenant row already in `world`.
pub async fn provision_tenant_keys(world: &FakeWorld, tenant: TenantId) {
    let state = world.uow.shared_state();
    let mut state = state.lock().await;
    let row = state
        .tenants
        .tenants
        .get_mut(&tenant)
        .expect("the tenant is seeded");
    let key = KmsKeyId(row.kms_key_id.clone());
    let seed = tenant.as_uuid().as_bytes()[15];
    row.convergence_secret_wrapped = wrapped(&key, seed).await;
    row.locator_secret_wrapped = wrapped(&key, seed.wrapping_add(1)).await;
    row.object_secret_wrapped = wrapped(&key, seed.wrapping_add(2)).await;
    let kek = TenantKek {
        tenant,
        version: KekVersion::FIRST,
        wrapped: Some(wrapped(&key, seed.wrapping_add(3)).await),
        kms_key_id: key.0,
        state: KekState::Active,
        created_at: world.clock.now(),
    };
    state.tenants.keks.insert((tenant, kek.version), kek);
}

async fn wrapped(key: &KmsKeyId, fill: u8) -> Vec<u8> {
    let material = KeyMaterial::new(vec![fill; 32]);
    FakeKms
        .wrap(key, &material)
        .await
        .expect("the fake KMS wraps anything")
}

/// Uploads `data` as file `name` in `parent` with a simple upload.
pub async fn upload_bytes(
    world: &FakeWorld,
    ctx: &RequestContext,
    parent: NodeId,
    name: &str,
    data: &[u8],
) -> Uploaded {
    let target = target_from(Some(parent), Some(name.to_owned()), None).expect("valid target");
    upload_to(world, ctx, target, data).await
}

/// Uploads `data` to `target` with a simple upload.
pub async fn upload_to(
    world: &FakeWorld,
    ctx: &RequestContext,
    target: UploadTarget,
    data: &[u8],
) -> Uploaded {
    let body = Bytes::copy_from_slice(data);
    let cmd = SimpleUpload {
        target,
        mime_type: "application/octet-stream".into(),
        body: Box::pin(futures::stream::iter([Ok(body)])),
    };
    simple_upload(&world.services, ctx, cmd)
        .await
        .expect("the upload succeeds")
}

/// A second tenant with its own keys and a personal drive for `subject`.
pub async fn other_tenant(world: &FakeWorld, subject: &str) -> (RequestContext, Node) {
    let tenant = TenantId::from_uuid(Uuid::from_u128(0xB));
    let at = crate::ports::Clock::now(&*world.clock);
    let mut row = test_tenant(tenant, at);
    row.short_id = "t1".into();
    let drive = DriveId::from_uuid(Uuid::from_u128(0xB0));
    let root = Node::root(
        tenant,
        drive,
        NewNode {
            id: NodeId::from_uuid(Uuid::from_u128(0xB1)),
            kind: NodeKind::Folder,
            name: NodeName::parse("My Drive").expect("a valid name"),
            created_by: SubjectId::new(subject),
            at,
        },
    );
    {
        let state = world.uow.shared_state();
        let mut state = state.lock().await;
        state.tenants.tenants.insert(tenant, row);
        state.drives.drives.insert(
            drive,
            Drive {
                id: drive,
                tenant,
                kind: DriveKind::Personal {
                    owner: SubjectId::new(subject),
                },
                name: "My Drive".into(),
                slug: rustdrive_domain::DriveSlug::personal(drive),
                root: root.id,
                created_by: SubjectId::new(subject),
                created_at: at,
            },
        );
        state.tree.nodes.insert(root.id, root.clone());
    }
    provision_tenant_keys(world, tenant).await;
    let mut ctx = world.ctx(subject);
    ctx.tenant = tenant;
    (ctx, root)
}
