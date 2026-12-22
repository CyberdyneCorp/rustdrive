//! What each organization sends to the model gateway (change `ai-metadata-pipeline`, AI15):
//! files and tokens per UTC day, in `ai_usage`. Reached through [`crate::uow::Tx::ai_usage`].
//! It is no storage usage and is charged to nobody; it stays when insights are deleted.

use async_trait::async_trait;
use rustdrive_domain::{TenantId, TokenCount};
use time::Date;

use crate::error::AppError;

/// One UTC day of a tenant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AiDailyUsage {
    pub day: Date,
    /// Files asked for.
    pub files: u64,
    pub tokens: TokenCount,
}

#[async_trait]
pub trait AiUsageRepo: Send {
    /// Counts one more file on `day` unless `limit` are counted already. `false`, and nothing
    /// changes, at the limit; concurrent requests never pass it.
    async fn take_file(
        &mut self,
        tenant: TenantId,
        day: Date,
        limit: u32,
    ) -> Result<bool, AppError>;

    /// Adds the tokens of an answer to `day`.
    async fn add_tokens(
        &mut self,
        tenant: TenantId,
        day: Date,
        tokens: TokenCount,
    ) -> Result<(), AppError>;

    /// The days with usage from `from` to `to`, both included, oldest first.
    async fn days(
        &mut self,
        tenant: TenantId,
        from: Date,
        to: Date,
    ) -> Result<Vec<AiDailyUsage>, AppError>;
}
