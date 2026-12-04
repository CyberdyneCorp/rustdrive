use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{Drive, DriveId, NodeId, TenantId};

use super::FakeTx;
use crate::error::AppError;
use crate::ports::{BackfillProgress, BackfillStep, NodeLink, RebacBackfillRepo};

#[derive(Debug, Clone, Default)]
pub struct BackfillTable {
    pub progress: BTreeMap<(TenantId, BackfillStep), BackfillProgress>,
}

fn limit(n: u16) -> usize {
    usize::from(n.max(1))
}

#[async_trait]
impl RebacBackfillRepo for FakeTx {
    async fn tenants_pending(
        &mut self,
        step: BackfillStep,
        n: u16,
    ) -> Result<Vec<TenantId>, AppError> {
        let state = self.state();
        let progress = &state.backfill.progress;
        Ok(state
            .tenants
            .tenants
            .keys()
            .filter(|t| !progress.get(&(**t, step)).is_some_and(|p| p.done))
            .take(limit(n))
            .copied()
            .collect())
    }

    async fn progress(
        &mut self,
        tenant: TenantId,
        step: BackfillStep,
    ) -> Result<BackfillProgress, AppError> {
        let progress = &self.state().backfill.progress;
        Ok(progress.get(&(tenant, step)).copied().unwrap_or_default())
    }

    async fn save_progress(
        &mut self,
        tenant: TenantId,
        step: BackfillStep,
        progress: BackfillProgress,
    ) -> Result<(), AppError> {
        self.state()
            .backfill
            .progress
            .insert((tenant, step), progress);
        Ok(())
    }

    async fn drives_after(
        &mut self,
        tenant: TenantId,
        after: Option<DriveId>,
        n: u16,
    ) -> Result<Vec<Drive>, AppError> {
        let mut drives: Vec<Drive> = self
            .state()
            .drives
            .drives
            .values()
            .filter(|d| d.tenant == tenant && after.is_none_or(|a| d.id.as_uuid() > a.as_uuid()))
            .cloned()
            .collect();
        drives.sort_by_key(|d| d.id.as_uuid());
        drives.truncate(limit(n));
        Ok(drives)
    }

    async fn nodes_after(
        &mut self,
        tenant: TenantId,
        after: Option<NodeId>,
        n: u16,
    ) -> Result<Vec<NodeLink>, AppError> {
        let mut nodes: Vec<NodeLink> = self
            .state()
            .tree
            .nodes
            .values()
            .filter(|n| n.tenant == tenant && after.is_none_or(|a| n.id.as_uuid() > a.as_uuid()))
            .map(|n| NodeLink {
                tenant: n.tenant,
                id: n.id,
                drive: n.drive,
                parent: n.parent,
                folder: n.is_folder(),
            })
            .collect();
        nodes.sort_by_key(|n| n.id.as_uuid());
        nodes.truncate(limit(n));
        Ok(nodes)
    }
}
