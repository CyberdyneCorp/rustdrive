//! `VersionHistory` (stub; owned by W3-VERSIONS).

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::VersionHistory;
use rustdrive_application::ports::page::{Page, PageRequest};
use rustdrive_domain::{BlobId, NodeId, TenantId, Version, VersionId};

use crate::error::pending;
use crate::tx::PgTx;

#[async_trait]
impl VersionHistory for PgTx {
    async fn get(
        &mut self,
        _tenant: TenantId,
        _id: VersionId,
    ) -> Result<Option<Version>, AppError> {
        Err(pending("VersionHistory::get"))
    }

    async fn list(
        &mut self,
        _tenant: TenantId,
        _node: NodeId,
        _page: &PageRequest,
    ) -> Result<Page<Version>, AppError> {
        Err(pending("VersionHistory::list"))
    }

    async fn count_for_blob(&mut self, _tenant: TenantId, _blob: BlobId) -> Result<u64, AppError> {
        Err(pending("VersionHistory::count_for_blob"))
    }
}
