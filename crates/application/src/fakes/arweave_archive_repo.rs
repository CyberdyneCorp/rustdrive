use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{ArchiveId, ArchiveState, ArweaveArchive, NodeId, TenantId, Timestamp};

use super::FakeTx;
use super::job_queue::JobTable;
use crate::error::AppError;
use crate::ports::ArweaveArchiveRepo;
use crate::ports::job_queue::JobState;

#[derive(Debug, Clone, Default)]
pub struct ArweaveArchiveTable {
    pub archives: BTreeMap<(TenantId, ArchiveId), ArweaveArchive>,
}

/// Whether a queued or running `arweave.upload` or `arweave.poll` job names `archive`.
fn has_live_job(jobs: &JobTable, archive: &ArweaveArchive) -> bool {
    let id = archive.id.to_string();
    jobs.jobs.values().any(|j| {
        let names = match j.kind.as_str() {
            "arweave.upload" => j.payload["archive"] == id.as_str(),
            "arweave.poll" => {
                j.payload["ref"] == "arweave_archive" && j.payload["id"] == id.as_str()
            }
            _ => false,
        };
        names
            && j.tenant == archive.tenant
            && matches!(j.state, JobState::Queued | JobState::Running)
    })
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

    async fn orphaned(
        &mut self,
        before: Timestamp,
        limit: u32,
    ) -> Result<Vec<ArweaveArchive>, AppError> {
        let state = self.state();
        let mut found: Vec<ArweaveArchive> = state
            .arweave_archives
            .archives
            .values()
            .filter(|a| matches!(a.state, ArchiveState::Pending | ArchiveState::Submitted))
            .filter(|a| a.updated_at < before && !has_live_job(&state.jobs, a))
            .cloned()
            .collect();
        found.sort_by_key(|a| (a.updated_at, a.id));
        found.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        Ok(found)
    }
}
