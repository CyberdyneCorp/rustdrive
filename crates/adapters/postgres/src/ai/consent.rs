//! `AiConsentRepo`: `tenant_ai`, one row per tenant that ever consented.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::AiConsentRepo;
use rustdrive_domain::{
    AiConsent, AiProvider, NoticeHash, SubjectId, TenantId, Timestamp, Withdrawal,
};
use uuid::Uuid;

use super::provider_id;
use crate::error::db_err;
use crate::tx::PgTx;

/// A row as stored.
struct Row {
    tenant_id: Uuid,
    provider_id: String,
    notice_sha256: Vec<u8>,
    consented_by: String,
    consented_at: Timestamp,
    withdrawn_by: Option<String>,
    withdrawn_at: Option<Timestamp>,
    lapsed_at: Option<Timestamp>,
}

fn to_consent(row: Row) -> Result<AiConsent, AppError> {
    let notice: [u8; 32] = row
        .notice_sha256
        .try_into()
        .map_err(|_| AppError::internal("tenant_ai: invalid notice hash in a stored row"))?;
    let withdrawn = row.withdrawn_by.zip(row.withdrawn_at);
    Ok(AiConsent {
        tenant: TenantId::from_uuid(row.tenant_id),
        provider: AiProvider {
            id: provider_id(&row.provider_id)?,
            notice: NoticeHash::from_bytes(notice),
        },
        given_by: SubjectId::new(row.consented_by),
        given_at: row.consented_at,
        withdrawn: withdrawn.map(|(by, at)| Withdrawal {
            by: SubjectId::new(by),
            at,
        }),
        lapsed_at: row.lapsed_at,
    })
}

#[async_trait]
impl AiConsentRepo for PgTx {
    async fn find(&mut self, tenant: TenantId) -> Result<Option<AiConsent>, AppError> {
        let row = sqlx::query_as!(
            Row,
            "SELECT tenant_id, provider_id, notice_sha256, consented_by, consented_at,
                    withdrawn_by, withdrawn_at, lapsed_at
             FROM tenant_ai WHERE tenant_id = $1",
            tenant.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(to_consent).transpose()
    }

    /// `FOR SHARE` conflicts with the `UPDATE`s of [`AiConsentRepo::withdraw`] and
    /// [`AiConsentRepo::give`]; results of the same tenant do not wait for each other.
    async fn lock(&mut self, tenant: TenantId) -> Result<Option<AiConsent>, AppError> {
        let row = sqlx::query_as!(
            Row,
            "SELECT tenant_id, provider_id, notice_sha256, consented_by, consented_at,
                    withdrawn_by, withdrawn_at, lapsed_at
             FROM tenant_ai WHERE tenant_id = $1
             FOR SHARE",
            tenant.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(to_consent).transpose()
    }

    async fn give(
        &mut self,
        tenant: TenantId,
        provider: &AiProvider,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<(), AppError> {
        sqlx::query!(
            "INSERT INTO tenant_ai (tenant_id, provider_id, notice_sha256, consented_by,
                                    consented_at)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (tenant_id) DO UPDATE
             SET provider_id = EXCLUDED.provider_id, notice_sha256 = EXCLUDED.notice_sha256,
                 consented_by = EXCLUDED.consented_by, consented_at = EXCLUDED.consented_at,
                 withdrawn_by = NULL, withdrawn_at = NULL, lapsed_at = NULL",
            tenant.as_uuid(),
            provider.id.as_str(),
            &provider.notice.as_bytes()[..],
            by.as_str(),
            at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn withdraw(
        &mut self,
        tenant: TenantId,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<bool, AppError> {
        let done = sqlx::query!(
            "UPDATE tenant_ai SET withdrawn_by = $2, withdrawn_at = $3
             WHERE tenant_id = $1 AND withdrawn_at IS NULL",
            tenant.as_uuid(),
            by.as_str(),
            at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() == 1)
    }

    /// Changes only rows whose date is wrong, so an ordinary sweep writes nothing. Each changed
    /// row passes the tenant gate, so a fence waits for it (phase 8, T5).
    async fn mark_lapses(&mut self, current: &AiProvider, at: Timestamp) -> Result<u64, AppError> {
        let done = sqlx::query!(
            "WITH wrong AS MATERIALIZED (
                 SELECT tenant_id, lapsed_at IS NULL AS lapses
                 FROM tenant_ai
                 WHERE withdrawn_at IS NULL
                   AND (lapsed_at IS NULL)
                       = ((provider_id, notice_sha256) IS DISTINCT FROM ($1, $2::bytea))
                   AND tenant_id IN (SELECT tenant_id FROM tenant_residency
                                     WHERE state = 'active')
             )
             UPDATE tenant_ai c
             SET lapsed_at = CASE WHEN w.lapses THEN $3::timestamptz END
             FROM wrong w
             WHERE c.tenant_id = w.tenant_id AND c.withdrawn_at IS NULL
               AND rustdrive_gate_tenant(w.tenant_id, false)",
            current.id.as_str(),
            &current.notice.as_bytes()[..],
            at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected())
    }

    async fn expired(
        &mut self,
        lapsed_by: Timestamp,
        limit: u16,
    ) -> Result<Vec<TenantId>, AppError> {
        let ids = sqlx::query_scalar!(
            "SELECT c.tenant_id FROM tenant_ai c
             WHERE (c.withdrawn_at IS NOT NULL OR c.lapsed_at <= $1)
               AND c.tenant_id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')
               AND EXISTS (SELECT 1 FROM ai_insights i WHERE i.tenant_id = c.tenant_id)
             ORDER BY c.tenant_id
             LIMIT $2",
            lapsed_by,
            i64::from(limit),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(ids.into_iter().map(TenantId::from_uuid).collect())
    }
}
