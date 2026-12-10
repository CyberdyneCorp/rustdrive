//! `AnchoringSettingsRepo`: a tenant's checkpoint-anchoring setting (`audit_anchoring`,
//! migration 0903; phase 6 decision C13). No row is anchoring off at the default interval.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::AnchoringSettingsRepo;
use rustdrive_domain::{AnchoringSettings, SubjectId, TenantId, Timestamp};
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;

struct Row {
    tenant_id: Uuid,
    enabled: bool,
    interval_minutes: i32,
    updated_by: Option<String>,
    updated_at: Option<Timestamp>,
}

impl TryFrom<Row> for AnchoringSettings {
    type Error = AppError;

    fn try_from(row: Row) -> Result<Self, AppError> {
        Ok(AnchoringSettings {
            tenant: TenantId::from_uuid(row.tenant_id),
            enabled: row.enabled,
            interval_minutes: u32::try_from(row.interval_minutes)
                .map_err(|_| AppError::internal("anchoring: bad interval"))?,
            updated_by: row.updated_by.map(SubjectId::new),
            updated_at: row.updated_at,
        })
    }
}

#[async_trait]
impl AnchoringSettingsRepo for PgTx {
    async fn get(&mut self, tenant: TenantId) -> Result<AnchoringSettings, AppError> {
        let row = sqlx::query_as!(
            Row,
            "SELECT tenant_id, enabled, interval_minutes, updated_by, updated_at
             FROM audit_anchoring WHERE tenant_id = $1",
            tenant.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map_or_else(
            || Ok(AnchoringSettings::disabled(tenant)),
            TryInto::try_into,
        )
    }

    async fn put(&mut self, settings: &AnchoringSettings) -> Result<(), AppError> {
        let interval = i32::try_from(settings.interval_minutes)
            .map_err(|_| AppError::invalid("the anchoring interval is out of range"))?;
        sqlx::query!(
            "INSERT INTO audit_anchoring (tenant_id, enabled, interval_minutes, updated_by,
                                          updated_at)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (tenant_id) DO UPDATE
             SET enabled = EXCLUDED.enabled,
                 interval_minutes = EXCLUDED.interval_minutes,
                 updated_by = EXCLUDED.updated_by,
                 updated_at = EXCLUDED.updated_at",
            settings.tenant.as_uuid(),
            settings.enabled,
            interval,
            settings.updated_by.as_ref().map(SubjectId::as_str),
            settings.updated_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    /// Only tenants `active` on this shard (phase 8, T5; see `residency.rs`).
    async fn enabled(&mut self) -> Result<Vec<AnchoringSettings>, AppError> {
        let rows = sqlx::query_as!(
            Row,
            "SELECT tenant_id, enabled, interval_minutes, updated_by, updated_at
             FROM audit_anchoring
             WHERE enabled
               AND tenant_id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')
             ORDER BY tenant_id",
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        rows.into_iter().map(TryInto::try_into).collect()
    }
}
