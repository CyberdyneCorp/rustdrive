//! Drives and shared-drive membership. Reached through [`crate::uow::Tx::drives`].
//!
//! Use cases decide access through [`crate::ports::authz::AuthzPort`], never by reading
//! membership here directly.

use async_trait::async_trait;
use rustdrive_domain::{Drive, DriveId, DriveMember, SubjectId, TenantId};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

#[async_trait]
pub trait DriveRepo: Send {
    async fn get(&mut self, tenant: TenantId, id: DriveId) -> Result<Option<Drive>, AppError>;

    /// Like [`Self::get`], and locks the drive row until the transaction ends, so membership
    /// changes of one drive run one after another (`SELECT ... FOR UPDATE`).
    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: DriveId,
    ) -> Result<Option<Drive>, AppError>;

    /// Drives with the given IDs that exist in `tenant`, in no particular order.
    async fn get_many(&mut self, tenant: TenantId, ids: &[DriveId])
    -> Result<Vec<Drive>, AppError>;

    async fn personal(
        &mut self,
        tenant: TenantId,
        owner: &SubjectId,
    ) -> Result<Option<Drive>, AppError>;

    /// Inserts `drive` together with its root folder (ID `drive.root`, named after the drive,
    /// created by `drive.created_by`) and returns `true`. Returns `false` and inserts nothing
    /// when it would be a second personal drive of the same owner (a concurrent first request
    /// won). Fails with `invalid_request` when the drive name is not a valid node name.
    async fn insert_if_absent(&mut self, drive: &Drive) -> Result<bool, AppError>;

    async fn rename(&mut self, tenant: TenantId, id: DriveId, name: &str) -> Result<(), AppError>;

    async fn members(
        &mut self,
        tenant: TenantId,
        drive: DriveId,
        page: &PageRequest,
    ) -> Result<Page<DriveMember>, AppError>;

    async fn member(
        &mut self,
        tenant: TenantId,
        drive: DriveId,
        subject: &SubjectId,
    ) -> Result<Option<DriveMember>, AppError>;

    /// Adds the member or changes their role.
    async fn put_member(&mut self, member: &DriveMember) -> Result<(), AppError>;

    /// Returns whether a member was removed.
    async fn remove_member(
        &mut self,
        tenant: TenantId,
        drive: DriveId,
        subject: &SubjectId,
    ) -> Result<bool, AppError>;
}
