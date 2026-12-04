//! Test support for uploads over the fakes (feature `fakes`).

use bytes::Bytes;
use rustdrive_domain::{KekState, KekVersion, NodeId, TenantId, TenantKek, UploadTarget};

use super::{SimpleUpload, Uploaded, simple_upload, target_from};
use crate::context::RequestContext;
use crate::fakes::{FakeKms, FakeWorld};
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
