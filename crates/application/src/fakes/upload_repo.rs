use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{TenantId, Timestamp, Upload, UploadId};
use uuid::Uuid;

use super::FakeTx;
use crate::error::AppError;
use crate::ports::UploadRepo;

#[derive(Debug, Clone, Default)]
pub struct UploadTable {
    pub uploads: BTreeMap<UploadId, Upload>,
    /// Chunk leases: owner and expiry.
    pub leases: BTreeMap<UploadId, (Uuid, Timestamp)>,
}

impl FakeTx {
    fn has_upload(&mut self, tenant: TenantId, id: UploadId) -> bool {
        let uploads = &self.state().uploads.uploads;
        uploads.get(&id).is_some_and(|u| u.tenant == tenant)
    }

    fn holds_lease(&mut self, tenant: TenantId, id: UploadId, owner: Uuid) -> bool {
        self.has_upload(tenant, id)
            && self
                .state()
                .uploads
                .leases
                .get(&id)
                .is_some_and(|(o, _)| *o == owner)
    }
}

#[async_trait]
impl UploadRepo for FakeTx {
    async fn insert(&mut self, upload: &Upload) -> Result<(), AppError> {
        let uploads = &mut self.state().uploads.uploads;
        if uploads.contains_key(&upload.id) {
            return Err(AppError::conflict("upload exists"));
        }
        uploads.insert(upload.id, upload.clone());
        Ok(())
    }

    async fn get(&mut self, tenant: TenantId, id: UploadId) -> Result<Option<Upload>, AppError> {
        let uploads = &self.state().uploads.uploads;
        Ok(uploads.get(&id).filter(|u| u.tenant == tenant).cloned())
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: UploadId,
    ) -> Result<Option<Upload>, AppError> {
        self.get(tenant, id).await
    }

    async fn update(&mut self, upload: &Upload) -> Result<(), AppError> {
        let slot = self
            .state()
            .uploads
            .uploads
            .get_mut(&upload.id)
            .filter(|u| u.tenant == upload.tenant)
            .ok_or_else(AppError::not_found)?;
        *slot = upload.clone();
        Ok(())
    }

    async fn take_lease(
        &mut self,
        tenant: TenantId,
        id: UploadId,
        owner: Uuid,
        (now, until): (Timestamp, Timestamp),
    ) -> Result<bool, AppError> {
        if !self.has_upload(tenant, id) {
            return Ok(false);
        }
        let leases = &mut self.state().uploads.leases;
        if leases
            .get(&id)
            .is_some_and(|(o, u)| *o != owner && *u >= now)
        {
            return Ok(false);
        }
        leases.insert(id, (owner, until));
        Ok(true)
    }

    async fn renew_lease(
        &mut self,
        tenant: TenantId,
        id: UploadId,
        owner: Uuid,
        until: Timestamp,
    ) -> Result<bool, AppError> {
        if !self.holds_lease(tenant, id, owner) {
            return Ok(false);
        }
        self.state().uploads.leases.insert(id, (owner, until));
        Ok(true)
    }

    async fn update_leased(
        &mut self,
        upload: &Upload,
        offset: u64,
        owner: Uuid,
    ) -> Result<bool, AppError> {
        let (tenant, id) = (upload.tenant, upload.id);
        let at_offset = self.state().uploads.uploads.get(&id).map(|u| u.offset) == Some(offset);
        if !at_offset || !self.holds_lease(tenant, id, owner) {
            return Ok(false);
        }
        self.state().uploads.leases.remove(&id);
        self.update(upload).await?;
        Ok(true)
    }

    async fn release_lease(
        &mut self,
        tenant: TenantId,
        id: UploadId,
        owner: Uuid,
    ) -> Result<(), AppError> {
        if self.holds_lease(tenant, id, owner) {
            self.state().uploads.leases.remove(&id);
        }
        Ok(())
    }

    async fn delete(&mut self, tenant: TenantId, id: UploadId) -> Result<(), AppError> {
        if self.has_upload(tenant, id) {
            let table = &mut self.state().uploads;
            table.uploads.remove(&id);
            table.leases.remove(&id);
        }
        Ok(())
    }

    async fn expired(&mut self, now: Timestamp, limit: u16) -> Result<Vec<Upload>, AppError> {
        let uploads = &self.state().uploads.uploads;
        Ok(uploads
            .values()
            .filter(|u| u.expires_at < now)
            .take(usize::from(limit))
            .cloned()
            .collect())
    }
}
