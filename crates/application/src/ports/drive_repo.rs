//! Drives and shared-drive membership. Reached through [`crate::uow::Tx::drives`].
//!
//! Use cases decide access through [`crate::ports::authz::AuthzPort`], not by reading
//! membership here. The one exception: membership changes and shared-drive renames re-read the
//! caller's own role under the drive's row lock (see `usecases::drives`).

use async_trait::async_trait;
use rustdrive_domain::{Drive, DriveId, DriveMember, DriveSlug, SubjectId, TenantId};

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

    /// The drive whose slug is `slug` (phase 4a, decision C6 of D-4a.6).
    async fn by_slug(
        &mut self,
        tenant: TenantId,
        slug: &DriveSlug,
    ) -> Result<Option<Drive>, AppError>;

    /// The slugs in `tenant` that are `base` or `base-<n>`: what
    /// [`DriveSlug::first_free`] steps over when a new shared drive is named.
    async fn slugs_like(
        &mut self,
        tenant: TenantId,
        base: &DriveSlug,
    ) -> Result<Vec<DriveSlug>, AppError>;

    /// Inserts `drive` together with its root folder (ID `drive.root`, named after the drive at
    /// creation, created by `drive.created_by`) and returns `true`. Roots cannot be renamed, so
    /// [`Self::rename`] leaves the root's name as it was; the drive's name is the one to show. Returns `false` and inserts nothing
    /// when it would be a second personal drive of the same owner (a concurrent first request
    /// won). Fails with `invalid_request` when the drive name is not a valid node name, and
    /// `conflict` when another drive of the tenant has the slug (a concurrent creation took it).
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

    /// Whether the drive has an organizer other than `except`.
    async fn has_other_organizer(
        &mut self,
        tenant: TenantId,
        drive: DriveId,
        except: &SubjectId,
    ) -> Result<bool, AppError>;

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
