//! `IdempotencyStore`: stored responses of JSON create requests (decision A14), keyed by
//! tenant, caller and `Idempotency-Key`.

use async_trait::async_trait;
use rustdrive_application::ports::IdempotencyStore;
use rustdrive_application::ports::idempotency_store::{
    IdempotencyKey, MAX_STORED_BODY, StoredResponse,
};
use rustdrive_application::{AppError, ErrorCode};
use rustdrive_domain::Timestamp;

use crate::error::db_err;
use crate::tx::PgTx;

#[async_trait]
impl IdempotencyStore for PgTx {
    async fn get(
        &mut self,
        key: &IdempotencyKey,
        now: Timestamp,
    ) -> Result<Option<StoredResponse>, AppError> {
        let row = sqlx::query!(
            r#"SELECT request_hash, status, content_type, body, created_at, expires_at
               FROM idempotency_keys
               WHERE tenant_id = $1 AND actor_id = $2 AND key = $3 AND expires_at > $4"#,
            key.tenant.as_uuid(),
            key.actor.as_str(),
            key.key,
            now,
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(|r| {
            Ok(StoredResponse {
                request_hash: r.request_hash,
                status: u16::try_from(r.status)
                    .map_err(|_| AppError::internal("stored status out of range"))?,
                content_type: r.content_type,
                body: r.body,
                created_at: r.created_at,
                expires_at: r.expires_at,
            })
        })
        .transpose()
    }

    /// Inserts the response, replacing an expired one that was not purged yet; a live one is a
    /// `conflict`.
    async fn put(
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
        let stored = sqlx::query_scalar!(
            r#"INSERT INTO idempotency_keys
                   (tenant_id, actor_id, key, request_hash, status, content_type, body,
                    created_at, expires_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
               ON CONFLICT (tenant_id, actor_id, key) DO UPDATE
                   SET request_hash = EXCLUDED.request_hash, status = EXCLUDED.status,
                       content_type = EXCLUDED.content_type, body = EXCLUDED.body,
                       created_at = EXCLUDED.created_at, expires_at = EXCLUDED.expires_at
                   WHERE idempotency_keys.expires_at <= EXCLUDED.created_at
               RETURNING true AS "stored!""#,
            key.tenant.as_uuid(),
            key.actor.as_str(),
            key.key,
            response.request_hash,
            status,
            response.content_type,
            response.body,
            response.created_at,
            response.expires_at,
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        match stored {
            Some(_) => Ok(()),
            None => Err(AppError::conflict("idempotency key already stored")),
        }
    }

    async fn purge_expired(&mut self, now: Timestamp, limit: u32) -> Result<u64, AppError> {
        let result = sqlx::query!(
            r#"DELETE FROM idempotency_keys
               WHERE (tenant_id, actor_id, key) IN (
                   SELECT tenant_id, actor_id, key FROM idempotency_keys
                   WHERE expires_at <= $1
                   LIMIT $2
                   FOR UPDATE SKIP LOCKED)"#,
            now,
            i64::from(limit),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(result.rows_affected())
    }
}
