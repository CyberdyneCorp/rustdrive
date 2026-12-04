//! `UploadRepo` (stub; owned by W3-UPLOAD).

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::UploadRepo;
use rustdrive_domain::{TenantId, Timestamp, Upload, UploadId};

use crate::error::pending;
use crate::tx::PgTx;

#[async_trait]
impl UploadRepo for PgTx {
    async fn insert(&mut self, _upload: &Upload) -> Result<(), AppError> {
        Err(pending("UploadRepo::insert"))
    }

    async fn get(&mut self, _tenant: TenantId, _id: UploadId) -> Result<Option<Upload>, AppError> {
        Err(pending("UploadRepo::get"))
    }

    async fn get_for_update(
        &mut self,
        _tenant: TenantId,
        _id: UploadId,
    ) -> Result<Option<Upload>, AppError> {
        Err(pending("UploadRepo::get_for_update"))
    }

    async fn update(&mut self, _upload: &Upload) -> Result<(), AppError> {
        Err(pending("UploadRepo::update"))
    }

    async fn delete(&mut self, _tenant: TenantId, _id: UploadId) -> Result<(), AppError> {
        Err(pending("UploadRepo::delete"))
    }

    async fn expired(&mut self, _now: Timestamp, _limit: u16) -> Result<Vec<Upload>, AppError> {
        Err(pending("UploadRepo::expired"))
    }
}
