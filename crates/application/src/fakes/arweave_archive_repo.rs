use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{ArchiveId, ArweaveArchive, NodeId, TenantId};

use super::FakeTx;
use crate::error::AppError;
use crate::ports::ArweaveArchiveRepo;

#[derive(Debug, Clone, Default)]
pub struct ArweaveArchiveTable {
    pub archives: BTreeMap<(TenantId, ArchiveId), ArweaveArchive>,
}

#[async_trait]
impl ArweaveArchiveRepo for FakeTx {
    async fn insert(&mut self, archive: &ArweaveArchive) -> Result<(), AppError> {
        let table = &mut self.state().arweave_archives.archives;
        table.insert((archive.tenant, archive.id), archive.clone());
        Ok(())
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        id: ArchiveId,
    ) -> Result<Option<ArweaveArchive>, AppError> {
        Ok(self
            .state()
            .arweave_archives
            .archives
            .get(&(tenant, id))
            .cloned())
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: ArchiveId,
    ) -> Result<Option<ArweaveArchive>, AppError> {
        ArweaveArchiveRepo::get(self, tenant, id).await
    }

    async fn for_file(
        &mut self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<Vec<ArweaveArchive>, AppError> {
        let mut archives: Vec<ArweaveArchive> = self
            .state()
            .arweave_archives
            .archives
            .values()
            .filter(|a| a.tenant == tenant && a.node == node)
            .cloned()
            .collect();
        archives.sort_by_key(|a| std::cmp::Reverse((a.created_at, a.id)));
        Ok(archives)
    }

    async fn update(&mut self, archive: &ArweaveArchive) -> Result<bool, AppError> {
        let table = &mut self.state().arweave_archives.archives;
        match table.get_mut(&(archive.tenant, archive.id)) {
            Some(row) => {
                *row = archive.clone();
                Ok(true)
            }
            None => Ok(false),
        }
    }
}
