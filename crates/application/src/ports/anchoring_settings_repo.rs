//! A tenant's checkpoint-anchoring setting (`audit_anchoring`, phase 6 C13). Reached through
//! [`crate::uow::Tx::anchoring_settings`]; the Postgres adapter is W2-ANCHOR's.

use async_trait::async_trait;
use rustdrive_domain::{AnchoringSettings, TenantId};

use crate::error::AppError;

#[async_trait]
pub trait AnchoringSettingsRepo: Send {
    /// The tenant's setting; [`AnchoringSettings::disabled`] when it never set one.
    async fn get(&mut self, tenant: TenantId) -> Result<AnchoringSettings, AppError>;

    /// Inserts or replaces the tenant's setting.
    async fn put(&mut self, settings: &AnchoringSettings) -> Result<(), AppError>;

    /// Every tenant with anchoring enabled, across tenants (the `audit.anchor_scan`
    /// singleton).
    async fn enabled(&mut self) -> Result<Vec<AnchoringSettings>, AppError>;
}
