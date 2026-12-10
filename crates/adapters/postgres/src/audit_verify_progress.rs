//! `AuditVerifyProgress`: how far the `audit.verify` singleton has verified each tenant's chain
//! (`audit_verify_progress`, migration 1035; phase 7, decision S14). Written by the API role;
//! a tenant without a row was never verified.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::audit::{
    AuditVerifyProgress, FailureReason, VerifyProgress, VerifyStatus,
};
use rustdrive_domain::{TenantId, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

use crate::Database;
use crate::error::db_err;

/// `audit_verify_progress` on its own pool.
#[derive(Debug, Clone)]
pub struct PgAuditVerifyProgress {
    pool: PgPool,
}

impl PgAuditVerifyProgress {
    pub fn new(db: &Database) -> Self {
        Self {
            pool: db.pool().clone(),
        }
    }
}

/// A tenant joined with its row, if any.
struct Row {
    tenant_id: Uuid,
    verified_seq: Option<i64>,
    verified_hash: Option<Vec<u8>>,
    verified_at: Option<Timestamp>,
    status: Option<String>,
    failed_seq: Option<i64>,
    failure_reason: Option<String>,
}

impl TryFrom<Row> for VerifyProgress {
    type Error = AppError;

    fn try_from(row: Row) -> Result<Self, AppError> {
        let tenant = TenantId::from_uuid(row.tenant_id);
        let Some(status) = row.status else {
            return Ok(Self::start(tenant));
        };
        let status = match (status.as_str(), row.failed_seq, row.failure_reason) {
            ("ok", _, _) => VerifyStatus::Ok,
            ("failed", Some(seq), Some(reason)) => VerifyStatus::Failed {
                seq,
                reason: FailureReason::parse(&reason)
                    .ok_or_else(|| AppError::internal("audit verify: unknown failure reason"))?,
            },
            _ => return Err(AppError::internal("audit verify: bad progress status")),
        };
        Ok(Self {
            tenant,
            verified_seq: row.verified_seq.unwrap_or(0),
            verified_hash: row.verified_hash,
            verified_at: row.verified_at,
            status,
        })
    }
}

#[async_trait]
impl AuditVerifyProgress for PgAuditVerifyProgress {
    /// Only tenants `active` on this shard (phase 8, T5; see `residency.rs`).
    async fn all(&self) -> Result<Vec<VerifyProgress>, AppError> {
        let rows = sqlx::query_as!(
            Row,
            r#"SELECT t.id AS tenant_id,
                      p.verified_seq AS "verified_seq?",
                      p.verified_hash AS "verified_hash?",
                      p.verified_at AS "verified_at?",
                      p.status AS "status?",
                      p.failed_seq AS "failed_seq?",
                      p.failure_reason AS "failure_reason?"
               FROM tenants t
               LEFT JOIN audit_verify_progress p ON p.tenant_id = t.id
               WHERE t.id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')
               ORDER BY t.id"#,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;
        rows.into_iter().map(TryInto::try_into).collect()
    }

    async fn save(&self, progress: &VerifyProgress) -> Result<(), AppError> {
        let (status, failed_seq, reason) = match &progress.status {
            VerifyStatus::Ok => ("ok", None, None),
            VerifyStatus::Failed { seq, reason } => ("failed", Some(*seq), Some(reason.as_str())),
        };
        let mut tx = self.pool.begin().await.map_err(db_err)?;
        if !crate::residency::passes(&mut tx, progress.tenant, false).await? {
            return Ok(());
        }
        sqlx::query!(
            "INSERT INTO audit_verify_progress (tenant_id, verified_seq, verified_hash,
                                                verified_at, status, failed_seq,
                                                failure_reason, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, now())
             ON CONFLICT (tenant_id) DO UPDATE
             SET verified_seq = EXCLUDED.verified_seq,
                 verified_hash = EXCLUDED.verified_hash,
                 verified_at = EXCLUDED.verified_at,
                 status = EXCLUDED.status,
                 failed_seq = EXCLUDED.failed_seq,
                 failure_reason = EXCLUDED.failure_reason,
                 updated_at = now()",
            progress.tenant.as_uuid(),
            progress.verified_seq,
            progress.verified_hash.as_deref(),
            progress.verified_at,
            status,
            failed_seq,
            reason,
        )
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        tx.commit().await.map_err(db_err)
    }
}
