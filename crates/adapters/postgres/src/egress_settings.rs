//! `EgressSettingsRepo`: a tenant's egress allowlist (`tenant_egress`, migration 0802; phase 5
//! decision C6). No row, or a `NULL` list, allows every public host; an empty array none.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::EgressSettingsRepo;
use rustdrive_domain::{EgressAllowlist, SubjectId, TenantId, Timestamp};

use crate::error::db_err;
use crate::tx::PgTx;

#[async_trait]
impl EgressSettingsRepo for PgTx {
    async fn allowlist(&mut self, tenant: TenantId) -> Result<EgressAllowlist, AppError> {
        let stored = sqlx::query_scalar!(
            "SELECT allowlist FROM tenant_egress WHERE tenant_id = $1",
            tenant.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        EgressAllowlist::parse(stored.flatten().as_deref())
            .map_err(|e| AppError::internal(format!("stored egress allowlist is invalid: {e}")))
    }

    async fn set_allowlist(
        &mut self,
        tenant: TenantId,
        allowlist: &EgressAllowlist,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<(), AppError> {
        let hosts: Option<Vec<String>> = allowlist
            .patterns()
            .map(|list| list.iter().map(|p| p.as_str().to_owned()).collect());
        sqlx::query!(
            "INSERT INTO tenant_egress (tenant_id, allowlist, updated_by, updated_at)
             VALUES ($1, $2::text[], $3, $4)
             ON CONFLICT (tenant_id) DO UPDATE
             SET allowlist = EXCLUDED.allowlist,
                 updated_by = EXCLUDED.updated_by,
                 updated_at = EXCLUDED.updated_at",
            tenant.as_uuid(),
            hosts.as_deref(),
            by.as_str(),
            at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }
}
