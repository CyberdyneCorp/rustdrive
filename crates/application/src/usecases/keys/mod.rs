//! Key rotation and crypto-shredding (tasks 10.1, 10.2).
//!
//! - **Rotation** ([`KeyManager::start_rotation`]): a new KEK version becomes active (new DEKs
//!   are wrapped under it at once), the old one is retired (it still unwraps DEKs not yet
//!   re-wrapped), and a `keys.rotate` job ([`RotationJob`]) re-wraps every live DEK batch by
//!   batch. Content is never re-encrypted. Progress (`key_rotations.resume_after`,
//!   `rewrapped`) commits with each batch, so a killed job resumes where it stopped. Each
//!   rotation has its own job; [`KeyManager::abort_rotation`] fails one whose job cannot finish.
//! - **DEK shredding**: the blob behind a version loses its wrapped DEK and its locator and is
//!   marked destroyed; every version sharing it reads as 410 `content_destroyed`.
//! - **KEK shredding**: every KEK version of the tenant is destroyed and a fresh KEK becomes
//!   active, so all existing content is unreadable while new uploads keep working. A running
//!   rotation is marked failed.
//!
//! Shredding never deletes stored objects: the ciphertext is unreadable without its key, and a
//! destroyed blob's convergent object key may already hold a newer, live blob of the same
//! content (migration 0140), so deleting it could destroy live data.
//!
//! Every operation needs the `drive.admin.keys` permission (403 and an audited `authz.denied`
//! event otherwise) and writes an audited `key.*` event. The operator CLI calls
//! [`KeyManager`] directly: it has no request context and is trusted.

mod rotation;
mod shred;
#[cfg(any(test, feature = "fakes"))]
pub mod testing;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use rustdrive_domain::{
    Cipher, KekState, KekVersion, KeyRotation, OrgId, Permission, RotationState, SubjectId, Tenant,
    TenantId, TenantKek, VersionId,
};

pub use rotation::{DEFAULT_BATCH, ROTATE_KIND, RotationJob, Step};

use crate::auth::permissions::authorize_permission;
use crate::content::ContentKeys;
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::kms::KmsKeyId;
use crate::ports::{Clock, IdGen, Kms, TenantRepo};
use crate::uow::UnitOfWork;
use crate::usecases::Services;
use crate::usecases::tenancy::SECRET_LEN;

/// A tenant's key state, for `GET /v1/admin/keys` and `rustdrive admin keys status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyStatus {
    /// The KEK version that wraps new DEKs.
    pub active_version: KekVersion,
    /// The cipher new blobs use.
    pub cipher: Cipher,
    /// The running rotation, or the most recent one.
    pub rotation: Option<KeyRotation>,
}

/// What to crypto-shred.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShredTarget {
    /// The blob behind this version, and so every version sharing that blob.
    Blob { version: VersionId },
    /// Every KEK of the tenant. `confirm` must repeat the tenant's ID.
    Tenant { confirm: TenantId },
}

/// The tenant's key state. Needs `drive.admin.keys`.
pub async fn status(s: &Services, ctx: &RequestContext) -> Result<KeyStatus, AppError> {
    authorize(s, ctx).await?;
    KeyManager::from_services(s).status(ctx.tenant).await
}

/// Starts rotating the caller's tenant's KEK, or resumes the running rotation. Needs
/// `drive.admin.keys`.
pub async fn rotate(s: &Services, ctx: &RequestContext) -> Result<KeyRotation, AppError> {
    authorize(s, ctx).await?;
    KeyManager::from_services(s)
        .start_rotation(ctx.tenant, &ctx.subject)
        .await
}

/// Crypto-shreds `target` in the caller's tenant. Irreversible. Needs `drive.admin.keys`.
pub async fn shred(
    s: &Services,
    ctx: &RequestContext,
    target: ShredTarget,
) -> Result<(), AppError> {
    authorize(s, ctx).await?;
    KeyManager::from_services(s)
        .shred(ctx.tenant, &ctx.subject, target)
        .await
}

/// 403 without `drive.admin.keys`, recording an audited `authz.denied` event. The HTTP
/// extractor checks first; this keeps every other interface honest.
async fn authorize(s: &Services, ctx: &RequestContext) -> Result<(), AppError> {
    authorize_permission(s, ctx, Permission::AdminKeys).await
}

/// Runs key operations for one tenant at a time. Holds only what keys need (no blob store), so
/// the operator CLI and the worker build it without the rest of [`Services`].
#[derive(Debug, Clone)]
pub struct KeyManager {
    uow: Arc<dyn UnitOfWork>,
    kms: Arc<dyn Kms>,
    /// Shared with the process's other use cases, so invalidating it drops their cached keys.
    keys: ContentKeys,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGen>,
}

impl KeyManager {
    pub fn new(
        uow: Arc<dyn UnitOfWork>,
        kms: Arc<dyn Kms>,
        keys: ContentKeys,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGen>,
    ) -> Self {
        Self {
            uow,
            kms,
            keys,
            clock,
            ids,
        }
    }

    pub fn from_services(s: &Services) -> Self {
        Self::new(
            s.uow.clone(),
            s.kms.clone(),
            s.keys.clone(),
            s.clock.clone(),
            s.ids.clone(),
        )
    }

    /// The tenant of organization `org` (operator commands name tenants by organization).
    pub async fn tenant_of(&self, org: &OrgId) -> Result<TenantId, AppError> {
        let mut tx = self.uow.begin().await?;
        let tenant = tx.tenants().find_by_org(org).await?;
        tenant.map(|t| t.id).ok_or_else(AppError::not_found)
    }

    pub async fn status(&self, tenant: TenantId) -> Result<KeyStatus, AppError> {
        let mut tx = self.uow.begin().await?;
        let row = tenant_row(tx.tenants(), tenant).await?;
        let active = active_kek(tx.tenants(), tenant).await?;
        let rotation = tx.tenants().latest_rotation(tenant).await?;
        Ok(KeyStatus {
            active_version: active.version,
            cipher: row.cipher,
            rotation,
        })
    }

    /// A new active KEK for `tenant`: fresh key material from the KMS, wrapped by the tenant's
    /// master key. Called before the transaction that stores it (KMS calls are slow).
    async fn new_kek(&self, tenant: &Tenant, version: KekVersion) -> Result<TenantKek, AppError> {
        let master = KmsKeyId(tenant.kms_key_id.clone());
        let material = self.kms.random(SECRET_LEN).await?;
        let wrapped = self.kms.wrap(&master, &material).await?;
        Ok(TenantKek {
            tenant: tenant.id,
            version,
            wrapped: Some(wrapped),
            kms_key_id: tenant.kms_key_id.clone(),
            state: KekState::Active,
            created_at: self.clock.now(),
        })
    }
}

async fn tenant_row(tenants: &mut dyn TenantRepo, tenant: TenantId) -> Result<Tenant, AppError> {
    tenants.get(tenant).await?.ok_or_else(AppError::not_found)
}

async fn active_kek(tenants: &mut dyn TenantRepo, tenant: TenantId) -> Result<TenantKek, AppError> {
    tenants
        .active_kek(tenant)
        .await?
        .ok_or_else(|| AppError::internal("the tenant has no active KEK"))
}

async fn running_rotation(
    tenants: &mut dyn TenantRepo,
    tenant: TenantId,
) -> Result<Option<KeyRotation>, AppError> {
    let latest = tenants.latest_rotation(tenant).await?;
    Ok(latest.filter(|r| r.state == RotationState::Running))
}

/// The actor recorded for operator commands run from the CLI.
pub fn operator() -> SubjectId {
    SubjectId::new("operator:cli")
}
