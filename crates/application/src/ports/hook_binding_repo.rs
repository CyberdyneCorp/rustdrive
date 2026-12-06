//! Hook bindings (`hook_bindings`, phase 5 C17–C19). Reached through
//! [`crate::uow::Tx::hook_bindings`]; the Postgres adapter is W2-HOOK-ADMIN's.

use async_trait::async_trait;
use rustdrive_domain::{HookBinding, HookBindingId, HookComponent, HookTrigger, TenantId};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

/// An enabled binding with the component version it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundHook {
    pub binding: HookBinding,
    pub component: HookComponent,
}

#[async_trait]
pub trait HookBindingRepo: Send {
    async fn insert(&mut self, binding: &HookBinding) -> Result<(), AppError>;

    async fn get(
        &mut self,
        tenant: TenantId,
        id: HookBindingId,
    ) -> Result<Option<HookBinding>, AppError>;

    /// [`Self::get`], locking the row until the transaction ends.
    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: HookBindingId,
    ) -> Result<Option<HookBinding>, AppError>;

    /// By trigger, priority, then ID.
    async fn list(
        &mut self,
        tenant: TenantId,
        page: &PageRequest,
    ) -> Result<Page<HookBinding>, AppError>;

    /// Replaces component, filter, priority, enabled, `fail_open` and `updated_at`. Returns
    /// whether the row exists.
    async fn update(&mut self, binding: &HookBinding) -> Result<bool, AppError>;

    async fn delete(&mut self, tenant: TenantId, id: HookBindingId) -> Result<bool, AppError>;

    /// The tenant's enabled bindings of `trigger` in run order: priority, then binding ID.
    async fn enabled(
        &mut self,
        tenant: TenantId,
        trigger: HookTrigger,
    ) -> Result<Vec<BoundHook>, AppError>;

    /// Whether the tenant has an enabled binding of `trigger` (one `EXISTS`): the upload commit
    /// enqueues `hook.post_commit` only then (C18).
    async fn any_enabled(
        &mut self,
        tenant: TenantId,
        trigger: HookTrigger,
    ) -> Result<bool, AppError>;
}
