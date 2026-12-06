//! Tenant credits in winston (`tenant_credits` and `credit_ledger`, phase 6 C12). Reached
//! through [`crate::uow::Tx::credits`]; the Postgres adapter is W2-ARCHIVE's.
//!
//! Every movement writes a ledger row in the caller's transaction. `reserve` locks the balance
//! row, so two concurrent reservations that together would overdraw cannot both succeed.

use async_trait::async_trait;
use rustdrive_domain::{CreditRef, LedgerEntry, SubjectId, TenantId, Timestamp, Winston};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

#[async_trait]
pub trait CreditsRepo: Send {
    /// The tenant's balance; zero when it never had credits.
    async fn balance(&mut self, tenant: TenantId) -> Result<Winston, AppError>;

    /// Adds `amount` (an operator grant) and returns the new balance.
    async fn grant(
        &mut self,
        tenant: TenantId,
        amount: Winston,
        actor: &SubjectId,
        at: Timestamp,
    ) -> Result<Winston, AppError>;

    /// Takes `amount` from the balance for `reference` and returns the new balance; a balance
    /// below `amount` is 402 `insufficient_credits` ([`AppError::insufficient_credits`]) and
    /// changes nothing.
    async fn reserve(
        &mut self,
        tenant: TenantId,
        amount: Winston,
        reference: CreditRef,
        actor: Option<&SubjectId>,
        at: Timestamp,
    ) -> Result<Winston, AppError>;

    /// Marks `reference`'s reservation spent. Settling twice, or after a refund, is a no-op
    /// that returns `false`.
    async fn settle(
        &mut self,
        tenant: TenantId,
        reference: CreditRef,
        at: Timestamp,
    ) -> Result<bool, AppError>;

    /// Returns `reference`'s reservation to the balance. Refunding twice, or after a
    /// settlement, is a no-op that returns `false`.
    async fn refund(
        &mut self,
        tenant: TenantId,
        reference: CreditRef,
        at: Timestamp,
    ) -> Result<bool, AppError>;

    /// The ledger, newest first.
    async fn ledger(
        &mut self,
        tenant: TenantId,
        page: &PageRequest,
    ) -> Result<Page<LedgerEntry>, AppError>;
}
