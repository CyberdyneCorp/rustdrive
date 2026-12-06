//! Hook run records (`hook_runs`, phase 5 C15, C18, C20). Reached through
//! [`crate::uow::Tx::hook_runs`]; the Postgres adapter is W2-HOOK-ADMIN's.

use async_trait::async_trait;
use rustdrive_domain::{
    HookBindingId, HookComponentId, HookRunRecord, TenantId, Timestamp, VersionId,
};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

#[async_trait]
pub trait HookRunRepo: Send {
    async fn insert(&mut self, run: &HookRunRecord) -> Result<(), AppError>;

    /// The component's runs, newest first.
    async fn list(
        &mut self,
        tenant: TenantId,
        component: HookComponentId,
        page: &PageRequest,
    ) -> Result<Page<HookRunRecord>, AppError>;

    /// Whether `binding` already has a `completed` run for `version`: a retried
    /// `hook.post_commit` job skips it (C18).
    async fn completed(
        &mut self,
        tenant: TenantId,
        version: VersionId,
        binding: HookBindingId,
    ) -> Result<bool, AppError>;

    /// Deletes up to `limit` runs recorded before `before`, in any tenant (the
    /// `hooks.run_retention` singleton). Returns how many.
    async fn delete_before(&mut self, before: Timestamp, limit: u32) -> Result<u64, AppError>;
}
