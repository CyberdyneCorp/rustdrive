//! `RemotePinningSettingsRepo`: a tenant's remote Pinning Service API (`ipfs_remote_pinning`,
//! migration 0900; phase 6 decisions C1 and C5). The token is stored sealed under the tenant
//! KEK; this repository never sees it in the clear.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::RemotePinningSettingsRepo;
use rustdrive_domain::{KekVersion, RemotePinning, SubjectId, TenantId, Timestamp};
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;

struct Row {
    tenant_id: Uuid,
    endpoint: String,
    token_sealed: Vec<u8>,
    kek_version: i32,
    enabled: bool,
    updated_by: String,
    updated_at: Timestamp,
}

impl TryFrom<Row> for RemotePinning {
    type Error = AppError;

    fn try_from(row: Row) -> Result<Self, AppError> {
        let version = u32::try_from(row.kek_version)
            .map_err(|_| AppError::internal("remote pinning: bad KEK version"))?;
        Ok(RemotePinning {
            tenant: TenantId::from_uuid(row.tenant_id),
            endpoint: row.endpoint,
            sealed_token: row.token_sealed,
            kek_version: KekVersion(version),
            enabled: row.enabled,
            updated_by: SubjectId::new(row.updated_by),
            updated_at: row.updated_at,
        })
    }
}

#[async_trait]
impl RemotePinningSettingsRepo for PgTx {
    async fn get(&mut self, tenant: TenantId) -> Result<Option<RemotePinning>, AppError> {
        let row = sqlx::query_as!(
            Row,
            "SELECT tenant_id, endpoint, token_sealed, kek_version, enabled, updated_by, updated_at
             FROM ipfs_remote_pinning WHERE tenant_id = $1",
            tenant.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(RemotePinning::try_from).transpose()
    }

    async fn put(&mut self, settings: &RemotePinning) -> Result<(), AppError> {
        let version = i32::try_from(settings.kek_version.0).map_err(AppError::internal)?;
        sqlx::query!(
            "INSERT INTO ipfs_remote_pinning
                 (tenant_id, endpoint, token_sealed, kek_version, enabled, updated_by, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (tenant_id) DO UPDATE
             SET endpoint = EXCLUDED.endpoint,
                 token_sealed = EXCLUDED.token_sealed,
                 kek_version = EXCLUDED.kek_version,
                 enabled = EXCLUDED.enabled,
                 updated_by = EXCLUDED.updated_by,
                 updated_at = EXCLUDED.updated_at",
            settings.tenant.as_uuid(),
            settings.endpoint,
            settings.sealed_token,
            version,
            settings.enabled,
            settings.updated_by.as_str(),
            settings.updated_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn delete(&mut self, tenant: TenantId) -> Result<bool, AppError> {
        let done = sqlx::query!(
            "DELETE FROM ipfs_remote_pinning WHERE tenant_id = $1",
            tenant.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() == 1)
    }
}
