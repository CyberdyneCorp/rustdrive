use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{EgressAllowlist, SubjectId, TenantId, Timestamp};

use super::FakeTx;
use crate::error::AppError;
use crate::ports::EgressSettingsRepo;

#[derive(Debug, Clone, Default)]
pub struct EgressSettingsTable {
    pub allowlists: BTreeMap<TenantId, EgressAllowlist>,
}

#[async_trait]
impl EgressSettingsRepo for FakeTx {
    async fn allowlist(&mut self, tenant: TenantId) -> Result<EgressAllowlist, AppError> {
        let table = &self.state().egress_settings.allowlists;
        Ok(table.get(&tenant).cloned().unwrap_or_default())
    }

    async fn set_allowlist(
        &mut self,
        tenant: TenantId,
        allowlist: &EgressAllowlist,
        _by: &SubjectId,
        _at: Timestamp,
    ) -> Result<(), AppError> {
        let table = &mut self.state().egress_settings.allowlists;
        table.insert(tenant, allowlist.clone());
        Ok(())
    }
}
