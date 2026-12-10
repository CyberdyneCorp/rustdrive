//! `ConfirmationTokenRepo`: confirmation tokens in `confirmation_tokens` (migration 0902; phase
//! 6 decision C8), stored by their SHA-256 only and found by it across tenants. The caller
//! compares every binding, the tenant included, before redeeming.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::ConfirmationTokenRepo;
use rustdrive_domain::{
    ConfirmationAction, ConfirmationToken, SubjectId, TenantId, Timestamp, TokenHash, Winston,
};
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;

struct Row {
    token_hash: Vec<u8>,
    tenant_id: Uuid,
    actor: String,
    action: String,
    target: Uuid,
    params_hash: Vec<u8>,
    cost: Option<i64>,
    expires_at: Timestamp,
    used_at: Option<Timestamp>,
}

impl TryFrom<Row> for ConfirmationToken {
    type Error = AppError;

    fn try_from(row: Row) -> Result<Self, AppError> {
        let corrupt = |what: &str| AppError::internal(format!("confirmation token: bad {what}"));
        let hash: [u8; 32] = row
            .token_hash
            .as_slice()
            .try_into()
            .map_err(|_| corrupt("hash"))?;
        Ok(ConfirmationToken {
            token_hash: TokenHash(hash),
            tenant: TenantId::from_uuid(row.tenant_id),
            actor: SubjectId::new(row.actor),
            action: ConfirmationAction::parse(&row.action).ok_or_else(|| corrupt("action"))?,
            target: row.target,
            params_hash: row
                .params_hash
                .as_slice()
                .try_into()
                .map_err(|_| corrupt("parameter hash"))?,
            cost: row
                .cost
                .map(|c| u64::try_from(c).map(Winston::new))
                .transpose()
                .map_err(|_| corrupt("cost"))?,
            expires_at: row.expires_at,
            used_at: row.used_at,
        })
    }
}

#[async_trait]
impl ConfirmationTokenRepo for PgTx {
    async fn insert(&mut self, token: &ConfirmationToken) -> Result<(), AppError> {
        let cost = token
            .cost
            .map(|c| i64::try_from(c.get()))
            .transpose()
            .map_err(|_| AppError::invalid("the cost is too large"))?;
        sqlx::query!(
            "INSERT INTO confirmation_tokens
                 (token_hash, tenant_id, actor, action, target, params_hash, cost, expires_at,
                  used_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
            &token.token_hash.0[..],
            token.tenant.as_uuid(),
            token.actor.as_str(),
            token.action.as_str(),
            token.target,
            &token.params_hash[..],
            cost,
            token.expires_at,
            token.used_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn get_for_update(
        &mut self,
        hash: &TokenHash,
    ) -> Result<Option<ConfirmationToken>, AppError> {
        let row = sqlx::query_as!(
            Row,
            "SELECT token_hash, tenant_id, actor, action, target, params_hash, cost, expires_at,
                    used_at
             FROM confirmation_tokens WHERE token_hash = $1 FOR UPDATE",
            &hash.0[..],
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(ConfirmationToken::try_from).transpose()
    }

    async fn mark_used(&mut self, hash: &TokenHash, at: Timestamp) -> Result<bool, AppError> {
        let done = sqlx::query!(
            "UPDATE confirmation_tokens SET used_at = $2
             WHERE token_hash = $1 AND used_at IS NULL",
            &hash.0[..],
            at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() == 1)
    }

    /// Only tenants `active` on this shard, through the tenant gate (phase 8, T5; see
    /// `residency.rs`).
    async fn purge_expired(&mut self, before: Timestamp, limit: u32) -> Result<u64, AppError> {
        let done = sqlx::query!(
            "DELETE FROM confirmation_tokens WHERE token_hash IN (
                 SELECT p.token_hash FROM (
                     SELECT token_hash, tenant_id FROM confirmation_tokens
                     WHERE expires_at < $1
                       AND tenant_id IN (SELECT tenant_id FROM tenant_residency
                                         WHERE state = 'active')
                     ORDER BY expires_at LIMIT $2) p
                 WHERE rustdrive_gate_tenant(p.tenant_id, false))",
            before,
            i64::from(limit),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected())
    }
}
