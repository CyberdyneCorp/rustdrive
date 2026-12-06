//! Uploaded hook components and their bytes (`hook_components`, phase 5 C19). Reached through
//! [`crate::uow::Tx::hook_components`]; the Postgres adapter is W2-HOOK-ADMIN's.

use async_trait::async_trait;
use bytes::Bytes;
use rustdrive_domain::{HookComponent, HookComponentId, HookName, TenantId};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

#[async_trait]
pub trait HookComponentRepo: Send {
    /// Stores a component version with its bytes. Fails with `conflict` when the name already
    /// has that version (two concurrent uploads of one name).
    async fn insert(&mut self, component: &HookComponent, wasm: &[u8]) -> Result<(), AppError>;

    /// The version the next upload of `name` gets: 1, or the highest plus one.
    async fn next_version(&mut self, tenant: TenantId, name: &HookName) -> Result<u32, AppError>;

    async fn get(
        &mut self,
        tenant: TenantId,
        id: HookComponentId,
    ) -> Result<Option<HookComponent>, AppError>;

    /// The component's bytes, for the hooks role's `NeedComponent`.
    async fn wasm(
        &mut self,
        tenant: TenantId,
        id: HookComponentId,
    ) -> Result<Option<Bytes>, AppError>;

    /// By name, then version.
    async fn list(
        &mut self,
        tenant: TenantId,
        page: &PageRequest,
    ) -> Result<Page<HookComponent>, AppError>;
}
