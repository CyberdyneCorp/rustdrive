use async_trait::async_trait;
use rustdrive_domain::{BlobId, NodeId, TenantId, Version, VersionId};

use super::{FakeTx, paginate};
use crate::error::AppError;
use crate::ports::VersionHistory;
use crate::ports::page::{Page, PageRequest};

#[async_trait]
impl VersionHistory for FakeTx {
    async fn get(&mut self, tenant: TenantId, id: VersionId) -> Result<Option<Version>, AppError> {
        let versions = &self.state().versions.versions;
        Ok(versions.get(&id).filter(|v| v.tenant == tenant).cloned())
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        page: &PageRequest,
    ) -> Result<Page<Version>, AppError> {
        let mut of_node: Vec<Version> = self
            .state()
            .versions
            .versions
            .values()
            .filter(|v| v.tenant == tenant && v.node == node)
            .cloned()
            .collect();
        of_node.sort_by_key(|v| std::cmp::Reverse(v.number));
        Ok(paginate(of_node, page))
    }

    async fn count_for_blob(&mut self, tenant: TenantId, blob: BlobId) -> Result<u64, AppError> {
        let versions = &self.state().versions.versions;
        let n = versions
            .values()
            .filter(|v| v.tenant == tenant && v.blob == blob)
            .count();
        Ok(n as u64)
    }
}
