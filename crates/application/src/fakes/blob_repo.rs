use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{Blob, BlobId, BlobState, KekState, KekVersion, Locator, TenantId};

use super::FakeTx;
use super::tenant_repo::TenantTable;
use crate::error::AppError;
use crate::ports::BlobRepo;

#[derive(Debug, Clone, Default)]
pub struct BlobTable {
    pub blobs: BTreeMap<BlobId, Blob>,
}

impl BlobTable {
    fn find_mut(&mut self, tenant: TenantId, id: BlobId) -> Result<&mut Blob, AppError> {
        self.blobs
            .get_mut(&id)
            .filter(|b| b.tenant == tenant)
            .ok_or_else(AppError::not_found)
    }
}

/// Whether the KEK version `blob` is wrapped under was shredded.
fn kek_destroyed(tenants: &TenantTable, blob: &Blob) -> bool {
    tenants
        .keks
        .get(&(blob.tenant, blob.kek_version))
        .is_some_and(|k| k.state == KekState::Destroyed)
}

#[async_trait]
impl BlobRepo for FakeTx {
    async fn get(&mut self, tenant: TenantId, id: BlobId) -> Result<Option<Blob>, AppError> {
        let blobs = &self.state().blobs.blobs;
        Ok(blobs.get(&id).filter(|b| b.tenant == tenant).cloned())
    }

    async fn find_by_locator(
        &mut self,
        tenant: TenantId,
        locator: &Locator,
    ) -> Result<Option<Blob>, AppError> {
        let state = self.state();
        Ok(state
            .blobs
            .blobs
            .values()
            .find(|b| b.tenant == tenant && b.locator.as_ref() == Some(locator))
            .filter(|b| b.state == BlobState::Active && !kek_destroyed(&state.tenants, b))
            .cloned())
    }

    async fn insert_or_get(&mut self, blob: &Blob) -> Result<Blob, AppError> {
        if let Some(locator) = &blob.locator {
            let state = self.state();
            let unreadable = state
                .blobs
                .blobs
                .values()
                .find(|b| b.tenant == blob.tenant && b.locator.as_ref() == Some(locator))
                .filter(|b| kek_destroyed(&state.tenants, b))
                .map(|b| b.id);
            if let Some(id) = unreadable {
                self.destroy(blob.tenant, id).await?;
            }
        }
        if let Some(locator) = &blob.locator
            && let Some(existing) = self.find_by_locator(blob.tenant, locator).await?
        {
            return Ok(existing);
        }
        self.state().blobs.blobs.insert(blob.id, blob.clone());
        Ok(blob.clone())
    }

    async fn add_refs(
        &mut self,
        tenant: TenantId,
        id: BlobId,
        delta: i64,
    ) -> Result<u64, AppError> {
        let blob = self.state().blobs.find_mut(tenant, id)?;
        let next = blob
            .refcount
            .checked_add_signed(delta)
            .ok_or_else(|| AppError::conflict("reference count would go below zero"))?;
        blob.refcount = next;
        Ok(next)
    }

    async fn destroy(&mut self, tenant: TenantId, id: BlobId) -> Result<(), AppError> {
        let blob = self.state().blobs.find_mut(tenant, id)?;
        blob.wrapped_dek = None;
        blob.locator = None;
        blob.state = BlobState::Destroyed;
        Ok(())
    }

    async fn needing_rewrap(
        &mut self,
        tenant: TenantId,
        target: KekVersion,
        after: Option<BlobId>,
        limit: u16,
    ) -> Result<Vec<Blob>, AppError> {
        let blobs = &self.state().blobs.blobs;
        Ok(blobs
            .values()
            .filter(|b| b.tenant == tenant && b.state == BlobState::Active)
            .filter(|b| b.kek_version != target && after.is_none_or(|a| b.id > a))
            .take(usize::from(limit))
            .cloned()
            .collect())
    }

    async fn rewrap(
        &mut self,
        tenant: TenantId,
        id: BlobId,
        wrapped_dek: &[u8],
        version: KekVersion,
    ) -> Result<(), AppError> {
        let blob = self.state().blobs.find_mut(tenant, id)?;
        if blob.state == BlobState::Destroyed {
            // Shredding wins over a concurrent rotation: never resurrect a DEK.
            return Ok(());
        }
        blob.wrapped_dek = Some(wrapped_dek.to_vec());
        blob.kek_version = version;
        Ok(())
    }
}
