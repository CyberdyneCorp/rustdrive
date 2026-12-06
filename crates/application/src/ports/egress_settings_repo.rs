//! A tenant's egress allowlist (`tenant_egress`, phase 5 C6). Reached through
//! [`crate::uow::Tx::egress_settings`]; the Postgres adapter is W2-EGRESS'.

use async_trait::async_trait;
use rustdrive_domain::{EgressAllowlist, SubjectId, TenantId, Timestamp};

use crate::error::AppError;

#[async_trait]
pub trait EgressSettingsRepo: Send {
    /// The tenant's allowlist; every public host ([`EgressAllowlist::any`]) when none is set.
    async fn allowlist(&mut self, tenant: TenantId) -> Result<EgressAllowlist, AppError>;

    /// Replaces the tenant's allowlist.
    async fn set_allowlist(
        &mut self,
        tenant: TenantId,
        allowlist: &EgressAllowlist,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<(), AppError>;
}
