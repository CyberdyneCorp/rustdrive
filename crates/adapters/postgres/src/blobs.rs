//! `BlobRepo` (stub; owned by W2-CONTENT).

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::BlobRepo;
use rustdrive_domain::{Blob, BlobId, KekVersion, Locator, TenantId};

use crate::error::pending;
use crate::tx::PgTx;

#[async_trait]
impl BlobRepo for PgTx {
    async fn get(&mut self, _tenant: TenantId, _id: BlobId) -> Result<Option<Blob>, AppError> {
        Err(pending("BlobRepo::get"))
    }

    async fn find_by_locator(
        &mut self,
        _tenant: TenantId,
        _locator: &Locator,
    ) -> Result<Option<Blob>, AppError> {
        Err(pending("BlobRepo::find_by_locator"))
    }

    async fn insert_or_get(&mut self, _blob: &Blob) -> Result<Blob, AppError> {
        Err(pending("BlobRepo::insert_or_get"))
    }

    async fn add_refs(
        &mut self,
        _tenant: TenantId,
        _id: BlobId,
        _delta: i64,
    ) -> Result<u64, AppError> {
        Err(pending("BlobRepo::add_refs"))
    }

    async fn destroy(&mut self, _tenant: TenantId, _id: BlobId) -> Result<(), AppError> {
        Err(pending("BlobRepo::destroy"))
    }

    async fn needing_rewrap(
        &mut self,
        _tenant: TenantId,
        _target: KekVersion,
        _after: Option<BlobId>,
        _limit: u16,
    ) -> Result<Vec<Blob>, AppError> {
        Err(pending("BlobRepo::needing_rewrap"))
    }

    async fn rewrap(
        &mut self,
        _tenant: TenantId,
        _id: BlobId,
        _wrapped_dek: &[u8],
        _version: KekVersion,
    ) -> Result<(), AppError> {
        Err(pending("BlobRepo::rewrap"))
    }
}
