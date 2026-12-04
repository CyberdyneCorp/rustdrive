//! `TenantRepo` (stub; owned by W2-TENANCY).

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::TenantRepo;
use rustdrive_domain::{KekState, KekVersion, KeyRotation, OrgId, Tenant, TenantId, TenantKek};

use crate::error::pending;
use crate::tx::PgTx;

#[async_trait]
impl TenantRepo for PgTx {
    async fn get(&mut self, _id: TenantId) -> Result<Option<Tenant>, AppError> {
        Err(pending("TenantRepo::get"))
    }

    async fn find_by_org(&mut self, _org: &OrgId) -> Result<Option<Tenant>, AppError> {
        Err(pending("TenantRepo::find_by_org"))
    }

    async fn insert_if_absent(&mut self, _tenant: &Tenant) -> Result<Tenant, AppError> {
        Err(pending("TenantRepo::insert_if_absent"))
    }

    async fn active_kek(&mut self, _tenant: TenantId) -> Result<Option<TenantKek>, AppError> {
        Err(pending("TenantRepo::active_kek"))
    }

    async fn kek(
        &mut self,
        _tenant: TenantId,
        _version: KekVersion,
    ) -> Result<Option<TenantKek>, AppError> {
        Err(pending("TenantRepo::kek"))
    }

    async fn insert_kek(&mut self, _kek: &TenantKek) -> Result<(), AppError> {
        Err(pending("TenantRepo::insert_kek"))
    }

    async fn set_kek_state(
        &mut self,
        _tenant: TenantId,
        _version: KekVersion,
        _state: KekState,
    ) -> Result<(), AppError> {
        Err(pending("TenantRepo::set_kek_state"))
    }

    async fn insert_rotation(&mut self, _rotation: &KeyRotation) -> Result<(), AppError> {
        Err(pending("TenantRepo::insert_rotation"))
    }

    async fn latest_rotation(
        &mut self,
        _tenant: TenantId,
    ) -> Result<Option<KeyRotation>, AppError> {
        Err(pending("TenantRepo::latest_rotation"))
    }

    async fn update_rotation(&mut self, _rotation: &KeyRotation) -> Result<(), AppError> {
        Err(pending("TenantRepo::update_rotation"))
    }
}
