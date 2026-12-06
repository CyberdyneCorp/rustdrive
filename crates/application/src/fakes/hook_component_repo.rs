use std::collections::BTreeMap;

use async_trait::async_trait;
use bytes::Bytes;
use rustdrive_domain::{HookComponent, HookComponentId, HookName, TenantId};

use super::{FakeTx, paginate};
use crate::error::AppError;
use crate::ports::HookComponentRepo;
use crate::ports::page::{Page, PageRequest};

#[derive(Debug, Clone, Default)]
pub struct HookComponentTable {
    pub components: BTreeMap<(TenantId, HookComponentId), (HookComponent, Bytes)>,
}

#[async_trait]
impl HookComponentRepo for FakeTx {
    async fn insert(&mut self, component: &HookComponent, wasm: &[u8]) -> Result<(), AppError> {
        let table = &mut self.state().hook_components.components;
        let taken = table.values().any(|(c, _)| {
            c.tenant == component.tenant
                && c.name == component.name
                && c.version == component.version
        });
        if taken {
            return Err(AppError::conflict(
                "another upload of this hook name took the version; retry",
            ));
        }
        let row = (component.clone(), Bytes::copy_from_slice(wasm));
        table.insert((component.tenant, component.id), row);
        Ok(())
    }

    async fn next_version(&mut self, tenant: TenantId, name: &HookName) -> Result<u32, AppError> {
        let highest = self
            .state()
            .hook_components
            .components
            .values()
            .filter(|(c, _)| c.tenant == tenant && &c.name == name)
            .map(|(c, _)| c.version)
            .max()
            .unwrap_or(0);
        Ok(highest + 1)
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        id: HookComponentId,
    ) -> Result<Option<HookComponent>, AppError> {
        let table = &self.state().hook_components.components;
        Ok(table.get(&(tenant, id)).map(|(c, _)| c.clone()))
    }

    async fn wasm(
        &mut self,
        tenant: TenantId,
        id: HookComponentId,
    ) -> Result<Option<Bytes>, AppError> {
        let table = &self.state().hook_components.components;
        Ok(table.get(&(tenant, id)).map(|(_, wasm)| wasm.clone()))
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        page: &PageRequest,
    ) -> Result<Page<HookComponent>, AppError> {
        let mut items: Vec<HookComponent> = self
            .state()
            .hook_components
            .components
            .values()
            .filter(|(c, _)| c.tenant == tenant)
            .map(|(c, _)| c.clone())
            .collect();
        items.sort_by(|a, b| (&a.name, a.version).cmp(&(&b.name, b.version)));
        Ok(paginate(items, page))
    }
}
