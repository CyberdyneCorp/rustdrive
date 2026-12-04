//! Durable tus upload state. Reached through [`crate::uow::Tx::uploads`].

use async_trait::async_trait;
use rustdrive_domain::{TenantId, Timestamp, Upload, UploadId};
use uuid::Uuid;

use crate::error::AppError;

#[async_trait]
pub trait UploadRepo: Send {
    async fn insert(&mut self, upload: &Upload) -> Result<(), AppError>;

    async fn get(&mut self, tenant: TenantId, id: UploadId) -> Result<Option<Upload>, AppError>;

    /// Locks the upload row until the transaction ends. Keep such transactions short: a chunk
    /// streams under a lease ([`Self::take_lease`]), never under this lock.
    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: UploadId,
    ) -> Result<Option<Upload>, AppError>;

    async fn update(&mut self, upload: &Upload) -> Result<(), AppError>;

    /// Takes the upload's chunk lease for `owner` until `until`, unless another owner holds a
    /// lease still valid at `now`. False if it does (or the upload is gone). A chunk streams
    /// under the lease with no transaction open, so only one node appends at a time.
    async fn take_lease(
        &mut self,
        tenant: TenantId,
        id: UploadId,
        owner: Uuid,
        (now, until): (Timestamp, Timestamp),
    ) -> Result<bool, AppError>;

    /// Extends `owner`'s lease to `until`. False if `owner` no longer holds it: another node
    /// took it after it lapsed, or it was released.
    async fn renew_lease(
        &mut self,
        tenant: TenantId,
        id: UploadId,
        owner: Uuid,
        until: Timestamp,
    ) -> Result<bool, AppError>;

    /// Like [`Self::update`], and releases the lease, but only while `owner` holds the lease
    /// and the stored offset is still `offset`. False (nothing written) otherwise.
    async fn update_leased(
        &mut self,
        upload: &Upload,
        offset: u64,
        owner: Uuid,
    ) -> Result<bool, AppError>;

    /// Releases `owner`'s lease, if it still holds it.
    async fn release_lease(
        &mut self,
        tenant: TenantId,
        id: UploadId,
        owner: Uuid,
    ) -> Result<(), AppError>;

    async fn delete(&mut self, tenant: TenantId, id: UploadId) -> Result<(), AppError>;

    /// Uploads (in any state) that expired before `now`, in any tenant: the
    /// expiry singleton's work list. Completed uploads are kept until then so a client can
    /// still read the result.
    async fn expired(&mut self, now: Timestamp, limit: u16) -> Result<Vec<Upload>, AppError>;
}
