//! Tenants, their KEK versions and key rotations. Reached through [`crate::uow::Tx::tenants`].

use async_trait::async_trait;
use rustdrive_domain::{KekState, KekVersion, KeyRotation, OrgId, Tenant, TenantId, TenantKek};

use crate::error::AppError;

#[async_trait]
pub trait TenantRepo: Send {
    async fn get(&mut self, id: TenantId) -> Result<Option<Tenant>, AppError>;

    async fn find_by_org(&mut self, org: &OrgId) -> Result<Option<Tenant>, AppError>;

    /// Inserts `tenant` unless a tenant for its organization exists, and returns the stored
    /// one. Concurrent first requests of one organization all get the same tenant; compare IDs
    /// to learn whether this call created it.
    async fn insert_if_absent(&mut self, tenant: &Tenant) -> Result<Tenant, AppError>;

    /// The KEK that wraps new DEKs.
    async fn active_kek(&mut self, tenant: TenantId) -> Result<Option<TenantKek>, AppError>;

    async fn kek(
        &mut self,
        tenant: TenantId,
        version: KekVersion,
    ) -> Result<Option<TenantKek>, AppError>;

    async fn insert_kek(&mut self, kek: &TenantKek) -> Result<(), AppError>;

    /// Moves a KEK to `state`; `Destroyed` also erases its wrapped bytes.
    async fn set_kek_state(
        &mut self,
        tenant: TenantId,
        version: KekVersion,
        state: KekState,
    ) -> Result<(), AppError>;

    async fn insert_rotation(&mut self, rotation: &KeyRotation) -> Result<(), AppError>;

    /// The running rotation, or the most recent one.
    async fn latest_rotation(&mut self, tenant: TenantId) -> Result<Option<KeyRotation>, AppError>;

    async fn update_rotation(&mut self, rotation: &KeyRotation) -> Result<(), AppError>;
}
