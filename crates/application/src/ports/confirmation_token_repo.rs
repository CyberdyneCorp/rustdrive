//! Confirmation tokens (`confirmation_tokens`, phase 6 C8), stored by their SHA-256 only.
//! Reached through [`crate::uow::Tx::confirmation_tokens`]; the Postgres adapter is
//! W1-CORE's (`postgres/src/confirmation_tokens.rs`).

use async_trait::async_trait;
use rustdrive_domain::{ConfirmationToken, Timestamp, TokenHash};

use crate::error::AppError;

#[async_trait]
pub trait ConfirmationTokenRepo: Send {
    async fn insert(&mut self, token: &ConfirmationToken) -> Result<(), AppError>;

    /// The token with this hash, locked until the transaction ends. The lookup crosses
    /// tenants: the caller compares the tenant, as every other binding, before using it.
    async fn get_for_update(
        &mut self,
        hash: &TokenHash,
    ) -> Result<Option<ConfirmationToken>, AppError>;

    /// Marks the token used at `at`; returns `false` when it was already used.
    async fn mark_used(&mut self, hash: &TokenHash, at: Timestamp) -> Result<bool, AppError>;

    /// Deletes up to `limit` tokens that expired before `before`, across tenants (the
    /// `confirmations.purge` singleton); returns how many.
    async fn purge_expired(&mut self, before: Timestamp, limit: u32) -> Result<u64, AppError>;
}
