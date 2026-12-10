//! `IdempotencyStore`: stored responses of JSON create requests (decision A14), keyed by
//! tenant, caller and `Idempotency-Key`. A claim in flight is a `pending` row whose
//! `expires_at` is the claim's lease.

use async_trait::async_trait;
use rustdrive_application::ports::IdempotencyStore;
use rustdrive_application::ports::idempotency_store::{
    Claim, ClaimRequest, IdempotencyKey, MAX_STORED_BODY, StoredResponse,
};
use rustdrive_application::{AppError, ErrorCode};
use rustdrive_domain::Timestamp;
use sqlx::types::Json;

use crate::error::db_err;
use crate::tx::PgTx;

/// One row, pending or finished.
struct Row {
    pending: bool,
    request_hash: Vec<u8>,
    status: i16,
    content_type: String,
    headers: Json<Vec<(String, String)>>,
    body: Vec<u8>,
    created_at: Timestamp,
    expires_at: Timestamp,
}

impl Row {
    fn into_response(self) -> Result<StoredResponse, AppError> {
        Ok(StoredResponse {
            request_hash: self.request_hash,
            status: u16::try_from(self.status)
                .map_err(|_| AppError::internal("stored status out of range"))?,
            content_type: self.content_type,
            headers: self.headers.0,
            body: self.body,
            created_at: self.created_at,
            expires_at: self.expires_at,
        })
    }

    fn into_claim(self) -> Result<Claim, AppError> {
        if self.pending {
            Ok(Claim::InFlight {
                request_hash: self.request_hash,
            })
        } else {
            self.into_response().map(Claim::Done)
        }
    }
}

impl PgTx {
    /// The row for `key`, pending or finished, expired or not.
    async fn idempotency_row(&mut self, key: &IdempotencyKey) -> Result<Option<Row>, AppError> {
        sqlx::query_as!(
            Row,
            r#"SELECT pending, request_hash, status, content_type,
                      headers AS "headers: Json<Vec<(String, String)>>", body, created_at,
                      expires_at
               FROM idempotency_keys
               WHERE tenant_id = $1 AND actor_id = $2 AND key = $3"#,
            key.tenant.as_uuid(),
            key.actor.as_str(),
            key.key,
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)
    }
}

#[async_trait]
impl IdempotencyStore for PgTx {
    async fn get(
        &mut self,
        key: &IdempotencyKey,
        now: Timestamp,
    ) -> Result<Option<StoredResponse>, AppError> {
        self.idempotency_row(key)
            .await?
            .filter(|row| !row.pending && row.expires_at > now)
            .map(Row::into_response)
            .transpose()
    }

    /// Inserts a pending row, replacing an expired row that was not purged yet; a live row is
    /// returned instead.
    async fn claim(
        &mut self,
        key: &IdempotencyKey,
        request: &ClaimRequest,
    ) -> Result<Claim, AppError> {
        let acquired = sqlx::query_scalar!(
            r#"INSERT INTO idempotency_keys
                   (tenant_id, actor_id, key, request_hash, status, content_type, body,
                    created_at, expires_at, pending)
               VALUES ($1, $2, $3, $4, 0, '', '', $5, $6, true)
               ON CONFLICT (tenant_id, actor_id, key) DO UPDATE
                   SET request_hash = EXCLUDED.request_hash, status = 0, content_type = '',
                       headers = '[]', body = '', created_at = EXCLUDED.created_at,
                       expires_at = EXCLUDED.expires_at, pending = true
                   WHERE idempotency_keys.expires_at <= EXCLUDED.created_at
               RETURNING true AS "acquired!""#,
            key.tenant.as_uuid(),
            key.actor.as_str(),
            key.key,
            request.request_hash,
            request.now,
            request.lease_expires_at,
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        if acquired.is_some() {
            return Ok(Claim::Acquired);
        }
        // The live row that won; gone only if it was released in between.
        match self.idempotency_row(key).await? {
            Some(row) => row.into_claim(),
            None => Err(AppError::conflict(
                "the idempotency key changed concurrently; retry the request",
            )),
        }
    }

    async fn complete(
        &mut self,
        key: &IdempotencyKey,
        response: &StoredResponse,
    ) -> Result<(), AppError> {
        if response.body.len() > MAX_STORED_BODY {
            return Err(AppError::new(
                ErrorCode::PayloadTooLarge,
                "response too large to store",
            ));
        }
        let status = i16::try_from(response.status)
            .map_err(|_| AppError::invalid("HTTP status out of range"))?;
        let result = sqlx::query!(
            r#"UPDATE idempotency_keys
               SET status = $5, content_type = $6, headers = $7, body = $8, created_at = $9,
                   expires_at = $10, pending = false
               WHERE tenant_id = $1 AND actor_id = $2 AND key = $3 AND pending
                 AND request_hash = $4"#,
            key.tenant.as_uuid(),
            key.actor.as_str(),
            key.key,
            response.request_hash,
            status,
            response.content_type,
            Json(&response.headers) as _,
            response.body,
            response.created_at,
            response.expires_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        if result.rows_affected() == 0 {
            return Err(AppError::conflict("no idempotency claim in flight"));
        }
        Ok(())
    }

    async fn release(&mut self, key: &IdempotencyKey, request_hash: &[u8]) -> Result<(), AppError> {
        sqlx::query!(
            r#"DELETE FROM idempotency_keys
               WHERE tenant_id = $1 AND actor_id = $2 AND key = $3 AND pending
                 AND request_hash = $4"#,
            key.tenant.as_uuid(),
            key.actor.as_str(),
            key.key,
            request_hash,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    /// Only tenants `active` on this shard, through the tenant gate (phase 8, T5; see
    /// `residency.rs`).
    async fn purge_expired(&mut self, now: Timestamp, limit: u32) -> Result<u64, AppError> {
        let result = sqlx::query!(
            r#"DELETE FROM idempotency_keys
               WHERE (tenant_id, actor_id, key) IN (
                   SELECT p.tenant_id, p.actor_id, p.key FROM (
                       SELECT tenant_id, actor_id, key FROM idempotency_keys
                       WHERE expires_at <= $1
                         AND tenant_id IN (SELECT tenant_id FROM tenant_residency
                                           WHERE state = 'active')
                       LIMIT $2
                       FOR UPDATE SKIP LOCKED) p
                   WHERE rustdrive_gate_tenant(p.tenant_id, false))"#,
            now,
            i64::from(limit),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(result.rows_affected())
    }
}
