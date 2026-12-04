use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{TenantId, Timestamp, Upload, UploadId, UploadState};

use super::FakeTx;
use crate::error::AppError;
use crate::ports::UploadRepo;

#[derive(Debug, Clone, Default)]
pub struct UploadTable {
    pub uploads: BTreeMap<UploadId, Upload>,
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

    async fn delete(&mut self, tenant: TenantId, id: UploadId) -> Result<(), AppError> {
        let uploads = &mut self.state().uploads.uploads;
        if uploads.get(&id).is_some_and(|u| u.tenant == tenant) {
            uploads.remove(&id);
        }
        Ok(())
    }

    async fn expired(&mut self, now: Timestamp, limit: u16) -> Result<Vec<Upload>, AppError> {
        let uploads = &self.state().uploads.uploads;
        Ok(uploads
            .values()
            .filter(|u| u.state == UploadState::Active && u.expires_at < now)
            .take(usize::from(limit))
            .cloned()
            .collect())
    }
}
