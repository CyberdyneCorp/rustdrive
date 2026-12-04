//! `DriveRepo` (stub; owned by W2-TENANCY).

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::DriveRepo;
use rustdrive_application::ports::page::{Page, PageRequest};
use rustdrive_domain::{Drive, DriveId, DriveMember, SubjectId, TenantId};

use crate::error::pending;
use crate::tx::PgTx;

#[async_trait]
impl DriveRepo for PgTx {
    async fn get(&mut self, _tenant: TenantId, _id: DriveId) -> Result<Option<Drive>, AppError> {
        Err(pending("DriveRepo::get"))
    }

    async fn get_many(
        &mut self,
        _tenant: TenantId,
        _ids: &[DriveId],
    ) -> Result<Vec<Drive>, AppError> {
        Err(pending("DriveRepo::get_many"))
    }

    async fn personal(
        &mut self,
        _tenant: TenantId,
        _owner: &SubjectId,
    ) -> Result<Option<Drive>, AppError> {
        Err(pending("DriveRepo::personal"))
    }

    async fn insert_if_absent(&mut self, _drive: &Drive) -> Result<bool, AppError> {
        Err(pending("DriveRepo::insert_if_absent"))
    }

    async fn rename(
        &mut self,
        _tenant: TenantId,
        _id: DriveId,
        _name: &str,
    ) -> Result<(), AppError> {
        Err(pending("DriveRepo::rename"))
    }

    async fn members(
        &mut self,
        _tenant: TenantId,
        _drive: DriveId,
        _page: &PageRequest,
    ) -> Result<Page<DriveMember>, AppError> {
        Err(pending("DriveRepo::members"))
    }

    async fn member(
        &mut self,
        _tenant: TenantId,
        _drive: DriveId,
        _subject: &SubjectId,
    ) -> Result<Option<DriveMember>, AppError> {
        Err(pending("DriveRepo::member"))
    }

    async fn put_member(&mut self, _member: &DriveMember) -> Result<(), AppError> {
        Err(pending("DriveRepo::put_member"))
    }

    async fn remove_member(
        &mut self,
        _tenant: TenantId,
        _drive: DriveId,
        _subject: &SubjectId,
    ) -> Result<bool, AppError> {
        Err(pending("DriveRepo::remove_member"))
    }
}
