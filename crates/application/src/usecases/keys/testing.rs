//! Test helpers (feature `fakes`): readable keys for the fake world's tenant, and blobs with
//! real encrypted content, so rotation and shredding can be checked by reading content back.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test helpers")]

use std::sync::Arc;

use bytes::Bytes;
use futures::StreamExt;
use rustdrive_domain::{
    Blob, BlobId, KekState, KekVersion, NodeId, SubjectId, TenantId, TenantKek, Version, VersionId,
};
use uuid::Uuid;

use crate::content::{ContentKeys, WriteKeys, encrypt_to_staging, read_range};
use crate::error::AppError;
use crate::fakes::{FakeKms, FakeWorld};
use crate::ports::kms::{KeyMaterial, KmsKeyId};
use crate::ports::{BlobStore, Kms};
use crate::uow::UnitOfWork;

/// Gives the fake world's tenant secrets and a KEK v1 that the fake KMS can unwrap.
pub async fn provision_keys(world: &FakeWorld) {
    let tenant = world.tenant();
    let state = world.uow.shared_state();
    let mut state = state.lock().await;
    let row = state.tenants.tenants.get_mut(&tenant).unwrap();
    let master = KmsKeyId(row.kms_key_id.clone());
    row.convergence_secret_wrapped = wrap(&master, 0x11).await;
    row.locator_secret_wrapped = wrap(&master, 0x22).await;
    row.object_secret_wrapped = wrap(&master, 0x33).await;
    let kek = TenantKek {
        tenant,
        version: KekVersion::FIRST,
        wrapped: Some(wrap(&master, 0x44).await),
        kms_key_id: master.0.clone(),
        state: KekState::Active,
        created_at: row.created_at,
    };
    state.tenants.keks.insert((tenant, kek.version), kek);
}

async fn wrap(master: &KmsKeyId, fill: u8) -> Vec<u8> {
    FakeKms
        .wrap(master, &KeyMaterial::new(vec![fill; 32]))
        .await
        .unwrap()
}

/// Encrypts `data` under a random DEK wrapped by the active KEK, stores it, and inserts blob
/// `id` with one reference.
pub async fn store_blob(
    uow: &dyn UnitOfWork,
    keys: &ContentKeys,
    store: Arc<dyn BlobStore>,
    tenant: TenantId,
    id: u128,
    data: &[u8],
) -> Blob {
    let write = {
        let mut tx = uow.begin().await.unwrap();
        keys.for_writing(tx.tenants(), tenant).await.unwrap()
    };
    let dek = WriteKeys::random_dek().unwrap();
    let object_key = write.random_object_key().unwrap();
    let body = futures::stream::iter([Ok(Bytes::copy_from_slice(data))]);
    let staged = encrypt_to_staging(
        store,
        object_key.clone(),
        &dek,
        write.header().unwrap(),
        Box::pin(body),
        u64::MAX,
    )
    .await
    .unwrap();
    let blob = write.blob(
        BlobId::from_uuid(Uuid::from_u128(id)),
        &staged,
        object_key,
        write.wrap_dek(&dek).unwrap(),
        None,
        time::OffsetDateTime::UNIX_EPOCH,
    );
    let mut tx = uow.begin().await.unwrap();
    let stored = tx.blobs().insert_or_get(&blob).await.unwrap();
    tx.blobs().add_refs(tenant, stored.id, 1).await.unwrap();
    tx.commit().await.unwrap();
    stored
}

/// Inserts version `id` of `node` pointing at `blob`.
pub async fn add_version(uow: &dyn UnitOfWork, blob: &Blob, node: NodeId, id: u128) -> VersionId {
    let version = Version {
        id: VersionId::from_uuid(Uuid::from_u128(id)),
        tenant: blob.tenant,
        node,
        number: 1,
        blob: blob.id,
        size: blob.size,
        mime_type: "application/octet-stream".into(),
        label: None,
        keep_forever: false,
        created_by: SubjectId::new("alice"),
        created_at: blob.created_at,
    };
    let mut tx = uow.begin().await.unwrap();
    tx.versions().insert(&version).await.unwrap();
    tx.commit().await.unwrap();
    version.id
}

/// Reads blob `id`'s whole content back through its stored row and wrapped DEK.
pub async fn read_blob(
    uow: &dyn UnitOfWork,
    keys: &ContentKeys,
    store: &dyn BlobStore,
    tenant: TenantId,
    id: BlobId,
) -> Result<Vec<u8>, AppError> {
    let mut tx = uow.begin().await?;
    let blob = tx
        .blobs()
        .get(tenant, id)
        .await?
        .ok_or_else(AppError::not_found)?;
    let dek = keys.dek_for_blob(tx.tenants(), &blob).await?;
    drop(tx);
    let mut stream = read_range(store, &blob, &dek, 0..blob.size).await?;
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        out.extend_from_slice(&chunk?);
    }
    Ok(out)
}
