//! Reads file versions. Reached through [`crate::uow::Tx::version_history`].

use async_trait::async_trait;
use rustdrive_domain::{BlobId, NodeId, TenantId, Version, VersionId};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

#[async_trait]
pub trait VersionHistory: Send {
    async fn get(&mut self, tenant: TenantId, id: VersionId) -> Result<Option<Version>, AppError>;

    /// Versions of `node`, newest first.
    async fn list(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        page: &PageRequest,
    ) -> Result<Page<Version>, AppError>;

    /// How many versions reference `blob` (consistency checks and shredding reports).
    async fn count_for_blob(&mut self, tenant: TenantId, blob: BlobId) -> Result<u64, AppError>;
}
