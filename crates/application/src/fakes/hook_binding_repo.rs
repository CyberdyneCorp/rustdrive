use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{HookBinding, HookBindingId, HookTrigger, TenantId};

use super::{FakeTx, paginate};
use crate::error::AppError;
use crate::ports::HookBindingRepo;
use crate::ports::hook_binding_repo::BoundHook;
use crate::ports::page::{Page, PageRequest};

#[derive(Debug, Clone, Default)]
pub struct HookBindingTable {
    pub bindings: BTreeMap<(TenantId, HookBindingId), HookBinding>,
}

#[async_trait]
impl HookBindingRepo for FakeTx {
    async fn insert(&mut self, binding: &HookBinding) -> Result<(), AppError> {
        let table = &mut self.state().hook_bindings.bindings;
        table.insert((binding.tenant, binding.id), binding.clone());
        Ok(())
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        id: HookBindingId,
    ) -> Result<Option<HookBinding>, AppError> {
        Ok(self
            .state()
            .hook_bindings
            .bindings
            .get(&(tenant, id))
            .cloned())
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: HookBindingId,
    ) -> Result<Option<HookBinding>, AppError> {
        HookBindingRepo::get(self, tenant, id).await
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        page: &PageRequest,
    ) -> Result<Page<HookBinding>, AppError> {
        let mut items: Vec<HookBinding> = self
            .state()
            .hook_bindings
            .bindings
            .values()
            .filter(|b| b.tenant == tenant)
            .cloned()
            .collect();
        items.sort_by_key(|b| (b.trigger, b.priority, b.id));
        Ok(paginate(items, page))
    }

    async fn update(&mut self, binding: &HookBinding) -> Result<bool, AppError> {
        let table = &mut self.state().hook_bindings.bindings;
        match table.get_mut(&(binding.tenant, binding.id)) {
            Some(row) => {
                *row = binding.clone();
                Ok(true)
            }
            None => Ok(false),
        }
    }

    async fn delete(&mut self, tenant: TenantId, id: HookBindingId) -> Result<bool, AppError> {
        let table = &mut self.state().hook_bindings.bindings;
        Ok(table.remove(&(tenant, id)).is_some())
    }

    async fn enabled(
        &mut self,
        tenant: TenantId,
        trigger: HookTrigger,
    ) -> Result<Vec<BoundHook>, AppError> {
        let state = self.state();
        let mut bound: Vec<BoundHook> = state
            .hook_bindings
            .bindings
            .values()
            .filter(|b| b.tenant == tenant && b.trigger == trigger && b.enabled)
            .filter_map(|b| {
                let (component, _) = state
                    .hook_components
                    .components
                    .get(&(tenant, b.component))?;
                Some(BoundHook {
                    binding: b.clone(),
                    component: component.clone(),
                })
            })
            .collect();
        bound.sort_by_key(|h| (h.binding.priority, h.binding.id));
        Ok(bound)
    }

    async fn any_enabled(
        &mut self,
        tenant: TenantId,
        trigger: HookTrigger,
    ) -> Result<bool, AppError> {
        Ok(self
            .state()
            .hook_bindings
            .bindings
            .values()
            .any(|b| b.tenant == tenant && b.trigger == trigger && b.enabled))
    }
}
