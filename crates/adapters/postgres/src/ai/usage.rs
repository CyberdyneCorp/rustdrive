//! `AiUsageRepo`: `ai_usage`, one row per tenant and UTC day.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::{AiDailyUsage, AiUsageRepo};
use rustdrive_domain::{TenantId, TokenUsage};
use sqlx::types::time::Date;

use super::{from_db, to_db};
use crate::error::db_err;
use crate::tx::PgTx;

#[async_trait]
impl AiUsageRepo for PgTx {
    /// The conflicting row's lock makes concurrent requests count one after the other.
    async fn take_file(
        &mut self,
        tenant: TenantId,
        day: Date,
        limit: u32,
    ) -> Result<bool, AppError> {
        let done = sqlx::query!(
            "INSERT INTO ai_usage (tenant_id, day, files)
             SELECT $1, $2, 1 WHERE $3::bigint > 0
             ON CONFLICT (tenant_id, day) DO UPDATE SET files = ai_usage.files + 1
             WHERE ai_usage.files < $3",
            tenant.as_uuid(),
            day,
            i64::from(limit),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() == 1)
    }

    async fn add_tokens(
        &mut self,
        tenant: TenantId,
        day: Date,
        tokens: TokenUsage,
    ) -> Result<(), AppError> {
        sqlx::query!(
            "INSERT INTO ai_usage (tenant_id, day, input_tokens, output_tokens)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (tenant_id, day) DO UPDATE
             SET input_tokens = ai_usage.input_tokens + EXCLUDED.input_tokens,
                 output_tokens = ai_usage.output_tokens + EXCLUDED.output_tokens",
            tenant.as_uuid(),
            day,
            to_db(tokens.input)?,
            to_db(tokens.output)?,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn days(
        &mut self,
        tenant: TenantId,
        from: Date,
        to: Date,
    ) -> Result<Vec<AiDailyUsage>, AppError> {
        let rows = sqlx::query!(
            "SELECT day, files, input_tokens, output_tokens FROM ai_usage
             WHERE tenant_id = $1 AND day BETWEEN $2 AND $3
             ORDER BY day",
            tenant.as_uuid(),
            from,
            to,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let days = rows.into_iter().map(|row| AiDailyUsage {
            day: row.day,
            files: from_db(row.files),
            tokens: TokenUsage {
                input: from_db(row.input_tokens),
                output: from_db(row.output_tokens),
            },
        });
        Ok(days.collect())
    }
}
