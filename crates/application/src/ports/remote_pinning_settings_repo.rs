//! A tenant's remote Pinning Service API settings (`ipfs_remote_pinning`, phase 6 C1 and C5).
//! Reached through [`crate::uow::Tx::remote_pinning_settings`]; the Postgres adapter is
//! W2-IPFS-PIN's.

use async_trait::async_trait;
use rustdrive_domain::{RemotePinning, TenantId};

use crate::error::AppError;

#[async_trait]
pub trait RemotePinningSettingsRepo: Send {
    /// The tenant's settings; `None` when none are configured.
    async fn get(&mut self, tenant: TenantId) -> Result<Option<RemotePinning>, AppError>;

    /// Inserts or replaces the tenant's settings.
    async fn put(&mut self, settings: &RemotePinning) -> Result<(), AppError>;

    /// Removes them; returns whether any existed.
    async fn delete(&mut self, tenant: TenantId) -> Result<bool, AppError>;
}
