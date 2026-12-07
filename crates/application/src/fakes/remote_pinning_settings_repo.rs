use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{RemotePinning, TenantId};

use super::FakeTx;
use crate::error::AppError;
use crate::ports::RemotePinningSettingsRepo;

#[derive(Debug, Clone, Default)]
pub struct RemotePinningTable {
    pub settings: BTreeMap<TenantId, RemotePinning>,
}

#[async_trait]
impl RemotePinningSettingsRepo for FakeTx {
    async fn get(&mut self, tenant: TenantId) -> Result<Option<RemotePinning>, AppError> {
        Ok(self.state().remote_pinning.settings.get(&tenant).cloned())
    }

    async fn put(&mut self, settings: &RemotePinning) -> Result<(), AppError> {
        let table = &mut self.state().remote_pinning.settings;
        table.insert(settings.tenant, settings.clone());
        Ok(())
    }

    async fn delete(&mut self, tenant: TenantId) -> Result<bool, AppError> {
        Ok(self
            .state()
            .remote_pinning
            .settings
            .remove(&tenant)
            .is_some())
    }
}
