use async_trait::async_trait;
use rustdrive_domain::{
    HookBindingId, HookComponentId, HookRunRecord, RunOutcome, TenantId, Timestamp, VersionId,
};

use super::{FakeTx, paginate};
use crate::error::AppError;
use crate::ports::HookRunRepo;
use crate::ports::page::{Page, PageRequest};

#[derive(Debug, Clone, Default)]
pub struct HookRunTable {
    pub runs: Vec<HookRunRecord>,
}

#[async_trait]
impl HookRunRepo for FakeTx {
    async fn insert(&mut self, run: &HookRunRecord) -> Result<(), AppError> {
        self.state().hook_runs.runs.push(run.clone());
        Ok(())
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        component: HookComponentId,
        page: &PageRequest,
    ) -> Result<Page<HookRunRecord>, AppError> {
        let mut items: Vec<HookRunRecord> = self
            .state()
            .hook_runs
            .runs
            .iter()
            .filter(|r| r.tenant == tenant && r.component == component)
            .cloned()
            .collect();
        items.sort_by_key(|r| std::cmp::Reverse((r.at, r.id)));
        Ok(paginate(items, page))
    }

    async fn completed(
        &mut self,
        tenant: TenantId,
        version: VersionId,
        binding: HookBindingId,
    ) -> Result<bool, AppError> {
        Ok(self.state().hook_runs.runs.iter().any(|r| {
            r.tenant == tenant
                && r.version == Some(version)
                && r.binding == Some(binding)
                && r.outcome == RunOutcome::Completed
        }))
    }

    async fn delete_before(&mut self, before: Timestamp, limit: u32) -> Result<u64, AppError> {
        let runs = &mut self.state().hook_runs.runs;
        let mut budget = usize::try_from(limit).unwrap_or(usize::MAX);
        let before_len = runs.len();
        runs.retain(|r| {
            let delete = r.at < before && budget > 0;
            if delete {
                budget -= 1;
            }
            !delete
        });
        Ok((before_len - runs.len()) as u64)
    }
}
