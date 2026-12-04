//! Durable tus upload state. Reached through [`crate::uow::Tx::uploads`].

use async_trait::async_trait;
use rustdrive_domain::{TenantId, Timestamp, Upload, UploadId};

use crate::error::AppError;

#[async_trait]
pub trait UploadRepo: Send {
    async fn insert(&mut self, upload: &Upload) -> Result<(), AppError>;

    async fn get(&mut self, tenant: TenantId, id: UploadId) -> Result<Option<Upload>, AppError>;

    /// Locks the upload so only one node appends a chunk at a time.
    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: UploadId,
    ) -> Result<Option<Upload>, AppError>;

    async fn update(&mut self, upload: &Upload) -> Result<(), AppError>;

    async fn delete(&mut self, tenant: TenantId, id: UploadId) -> Result<(), AppError>;

    /// Uploads (in any state) that expired before `now`, in any tenant: the
    /// expiry singleton's work list. Completed uploads are kept until then so a client can
    /// still read the result.
    async fn expired(&mut self, now: Timestamp, limit: u16) -> Result<Vec<Upload>, AppError>;
}
