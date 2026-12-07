use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{SitePath, SiteSnapshot, SnapshotFile, SnapshotId, TenantId};

use super::FakeTx;
use crate::error::AppError;
use crate::ports::SiteSnapshotRepo;

#[derive(Debug, Clone, Default)]
pub struct SiteSnapshotTable {
    pub snapshots: BTreeMap<(TenantId, SnapshotId), SiteSnapshot>,
    /// Files by snapshot and path, as the `(tenant_id, snapshot_id, path)` primary key.
    pub files: BTreeMap<(TenantId, SnapshotId, SitePath), SnapshotFile>,
}

/// Whether `path` lies under directory `prefix` (every path lies under the root).
fn under(path: &SitePath, prefix: &SitePath) -> bool {
    prefix.is_root()
        || path
            .as_str()
            .strip_prefix(prefix.as_str())
            .is_some_and(|rest| rest.starts_with('/'))
}

#[async_trait]
impl SiteSnapshotRepo for FakeTx {
    async fn insert(
        &mut self,
        snapshot: &SiteSnapshot,
        files: &[SnapshotFile],
    ) -> Result<(), AppError> {
        let table = &mut self.state().site_snapshots;
        let key = (snapshot.tenant, snapshot.id);
        if table.snapshots.contains_key(&key) {
            return Err(AppError::conflict("snapshots are never replaced"));
        }
        table.snapshots.insert(key, snapshot.clone());
        for file in files {
            let file_key = (file.tenant, file.snapshot, file.path.clone());
            table.files.insert(file_key, file.clone());
        }
        Ok(())
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        id: SnapshotId,
    ) -> Result<Option<SiteSnapshot>, AppError> {
        let table = &self.state().site_snapshots.snapshots;
        Ok(table.get(&(tenant, id)).cloned())
    }

    async fn file(
        &mut self,
        tenant: TenantId,
        snapshot: SnapshotId,
        path: &SitePath,
    ) -> Result<Option<SnapshotFile>, AppError> {
        let table = &self.state().site_snapshots.files;
        Ok(table.get(&(tenant, snapshot, path.clone())).cloned())
    }

    async fn files_under(
        &mut self,
        tenant: TenantId,
        snapshot: SnapshotId,
        prefix: &SitePath,
        limit: u32,
    ) -> Result<Vec<SnapshotFile>, AppError> {
        let table = &self.state().site_snapshots.files;
        Ok(table
            .values()
            .filter(|f| f.tenant == tenant && f.snapshot == snapshot && under(&f.path, prefix))
            .take(limit as usize)
            .cloned()
            .collect())
    }
}
