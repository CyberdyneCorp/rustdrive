use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{NodeId, TenantId, Version, VersionId};

use super::FakeTx;
use crate::error::AppError;
use crate::ports::VersionWriter;

#[derive(Debug, Clone, Default)]
pub struct VersionTable {
    pub versions: BTreeMap<VersionId, Version>,
}

#[async_trait]
impl VersionWriter for FakeTx {
    async fn next_number(&mut self, tenant: TenantId, node: NodeId) -> Result<u32, AppError> {
        let versions = &self.state().versions.versions;
        let last = versions
            .values()
            .filter(|v| v.tenant == tenant && v.node == node)
            .map(|v| v.number)
            .max()
            .unwrap_or(0);
        Ok(last + 1)
    }

    async fn insert(&mut self, version: &Version) -> Result<(), AppError> {
        let versions = &mut self.state().versions.versions;
        if versions.contains_key(&version.id) {
            return Err(AppError::conflict("version exists"));
        }
        versions.insert(version.id, version.clone());
        Ok(())
    }

    async fn update(&mut self, version: &Version) -> Result<(), AppError> {
        let stored = self
            .state()
            .versions
            .versions
            .get_mut(&version.id)
            .filter(|v| v.tenant == version.tenant)
            .ok_or_else(AppError::not_found)?;
        stored.label.clone_from(&version.label);
        stored.keep_forever = version.keep_forever;
        Ok(())
    }

    async fn delete(&mut self, tenant: TenantId, id: VersionId) -> Result<(), AppError> {
        let versions = &mut self.state().versions.versions;
        if versions.get(&id).is_some_and(|v| v.tenant == tenant) {
            versions.remove(&id);
            Ok(())
        } else {
            Err(AppError::not_found())
        }
    }
}
