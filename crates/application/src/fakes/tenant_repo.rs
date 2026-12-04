use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{KekState, KekVersion, KeyRotation, OrgId, Tenant, TenantId, TenantKek};

use super::FakeTx;
use crate::error::AppError;
use crate::ports::TenantRepo;

#[derive(Debug, Clone, Default)]
pub struct TenantTable {
    pub tenants: BTreeMap<TenantId, Tenant>,
    pub keks: BTreeMap<(TenantId, KekVersion), TenantKek>,
    pub rotations: Vec<KeyRotation>,
}

#[async_trait]
impl TenantRepo for FakeTx {
    async fn get(&mut self, id: TenantId) -> Result<Option<Tenant>, AppError> {
        Ok(self.state().tenants.tenants.get(&id).cloned())
    }

    async fn find_by_org(&mut self, org: &OrgId) -> Result<Option<Tenant>, AppError> {
        let t = &self.state().tenants.tenants;
        Ok(t.values().find(|t| &t.org == org).cloned())
    }

    async fn insert_if_absent(&mut self, tenant: &Tenant) -> Result<Tenant, AppError> {
        if let Some(existing) = self.find_by_org(&tenant.org).await? {
            return Ok(existing);
        }
        let table = &mut self.state().tenants.tenants;
        table.insert(tenant.id, tenant.clone());
        Ok(tenant.clone())
    }

    async fn active_kek(&mut self, tenant: TenantId) -> Result<Option<TenantKek>, AppError> {
        let keks = &self.state().tenants.keks;
        Ok(keks
            .values()
            .find(|k| k.tenant == tenant && k.state == KekState::Active)
            .cloned())
    }

    async fn kek(
        &mut self,
        tenant: TenantId,
        version: KekVersion,
    ) -> Result<Option<TenantKek>, AppError> {
        Ok(self.state().tenants.keks.get(&(tenant, version)).cloned())
    }

    async fn insert_kek(&mut self, kek: &TenantKek) -> Result<(), AppError> {
        let keks = &mut self.state().tenants.keks;
        if keks.contains_key(&(kek.tenant, kek.version)) {
            return Err(AppError::conflict("KEK version exists"));
        }
        keks.insert((kek.tenant, kek.version), kek.clone());
        Ok(())
    }

    async fn set_kek_state(
        &mut self,
        tenant: TenantId,
        version: KekVersion,
        state: KekState,
    ) -> Result<(), AppError> {
        let kek = self
            .state()
            .tenants
            .keks
            .get_mut(&(tenant, version))
            .ok_or_else(AppError::not_found)?;
        kek.state = state;
        if state == KekState::Destroyed {
            kek.wrapped = None;
        }
        Ok(())
    }

    async fn insert_rotation(&mut self, rotation: &KeyRotation) -> Result<(), AppError> {
        self.state().tenants.rotations.push(rotation.clone());
        Ok(())
    }

    async fn latest_rotation(&mut self, tenant: TenantId) -> Result<Option<KeyRotation>, AppError> {
        let rotations = &self.state().tenants.rotations;
        Ok(rotations.iter().rev().find(|r| r.tenant == tenant).cloned())
    }

    async fn update_rotation(&mut self, rotation: &KeyRotation) -> Result<(), AppError> {
        let rotations = &mut self.state().tenants.rotations;
        let slot = rotations
            .iter_mut()
            .find(|r| r.id == rotation.id && r.tenant == rotation.tenant)
            .ok_or_else(AppError::not_found)?;
        *slot = rotation.clone();
        Ok(())
    }
}
