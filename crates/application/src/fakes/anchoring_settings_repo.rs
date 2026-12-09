use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{AnchoringSettings, TenantId};

use super::FakeTx;
use crate::error::AppError;
use crate::ports::AnchoringSettingsRepo;

#[derive(Debug, Clone, Default)]
pub struct AnchoringSettingsTable {
    pub settings: BTreeMap<TenantId, AnchoringSettings>,
}

#[async_trait]
impl AnchoringSettingsRepo for FakeTx {
    async fn get(&mut self, tenant: TenantId) -> Result<AnchoringSettings, AppError> {
        let table = &self.state().anchoring_settings.settings;
        Ok(table
            .get(&tenant)
            .cloned()
            .unwrap_or_else(|| AnchoringSettings::disabled(tenant)))
    }

    async fn put(&mut self, settings: &AnchoringSettings) -> Result<(), AppError> {
        let table = &mut self.state().anchoring_settings.settings;
        table.insert(settings.tenant, settings.clone());
        Ok(())
    }

    async fn enabled(&mut self) -> Result<Vec<AnchoringSettings>, AppError> {
        let table = &self.state().anchoring_settings.settings;
        Ok(table.values().filter(|s| s.enabled).cloned().collect())
    }
}
