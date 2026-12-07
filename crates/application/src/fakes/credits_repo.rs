use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{
    CreditRef, LedgerEntry, LedgerKind, SubjectId, TenantId, Timestamp, Winston,
};

use super::{FakeTx, paginate};
use crate::error::AppError;
use crate::ports::CreditsRepo;
use crate::ports::page::{Page, PageRequest};

/// Balances, the ledger (oldest first) and each reservation's amount and whether it ended.
#[derive(Debug, Clone, Default)]
pub struct CreditTable {
    pub balances: BTreeMap<TenantId, Winston>,
    pub ledger: Vec<LedgerEntry>,
    pub reservations: BTreeMap<(TenantId, CreditRef), (Winston, bool)>,
}

impl CreditTable {
    fn record(&mut self, entry: LedgerEntry) {
        self.ledger.push(entry);
    }

    /// Ends `reference`'s open reservation; returns its amount, or `None` when there is no
    /// open one.
    fn end(&mut self, tenant: TenantId, reference: CreditRef) -> Option<Winston> {
        match self.reservations.get_mut(&(tenant, reference)) {
            Some((amount, ended)) if !*ended => {
                *ended = true;
                Some(*amount)
            }
            _ => None,
        }
    }
}

fn overflow() -> AppError {
    AppError::invalid("the balance would overflow")
}

/// `balance + amount`, at most `i64::MAX` as the `bigint` column holds.
fn credited(balance: Winston, amount: Winston) -> Result<Winston, AppError> {
    balance
        .checked_add(amount)
        .filter(|b| i64::try_from(b.get()).is_ok())
        .ok_or_else(overflow)
}

#[async_trait]
impl CreditsRepo for FakeTx {
    async fn balance(&mut self, tenant: TenantId) -> Result<Winston, AppError> {
        let balances = &self.state().credits.balances;
        Ok(balances.get(&tenant).copied().unwrap_or(Winston::ZERO))
    }

    async fn grant(
        &mut self,
        tenant: TenantId,
        amount: Winston,
        actor: &SubjectId,
        at: Timestamp,
    ) -> Result<Winston, AppError> {
        let table = &mut self.state().credits;
        let balance = table.balances.entry(tenant).or_default();
        *balance = credited(*balance, amount)?;
        let now = *balance;
        table.record(LedgerEntry {
            tenant,
            kind: LedgerKind::Grant,
            amount,
            reference: None,
            actor: Some(actor.clone()),
            at,
        });
        Ok(now)
    }

    async fn reserve(
        &mut self,
        tenant: TenantId,
        amount: Winston,
        reference: CreditRef,
        actor: Option<&SubjectId>,
        at: Timestamp,
    ) -> Result<Winston, AppError> {
        if i64::try_from(amount.get()).is_err() {
            return Err(AppError::invalid("the amount is too large"));
        }
        let table = &mut self.state().credits;
        // The balance first, then the duplicate, in the Postgres adapter's order.
        let balance = table.balances.get(&tenant).copied().unwrap_or_default();
        let left = balance
            .checked_sub(amount)
            .ok_or_else(|| AppError::insufficient_credits(balance, amount))?;
        if table.reservations.contains_key(&(tenant, reference)) {
            return Err(AppError::conflict("this upload already has a reservation"));
        }
        table.balances.insert(tenant, left);
        table
            .reservations
            .insert((tenant, reference), (amount, false));
        table.record(LedgerEntry {
            tenant,
            kind: LedgerKind::Reserve,
            amount,
            reference: Some(reference),
            actor: actor.cloned(),
            at,
        });
        Ok(left)
    }

    async fn settle(
        &mut self,
        tenant: TenantId,
        reference: CreditRef,
        at: Timestamp,
    ) -> Result<bool, AppError> {
        let table = &mut self.state().credits;
        let Some(amount) = table.end(tenant, reference) else {
            return Ok(false);
        };
        table.record(LedgerEntry {
            tenant,
            kind: LedgerKind::Settle,
            amount,
            reference: Some(reference),
            actor: None,
            at,
        });
        Ok(true)
    }

    async fn refund(
        &mut self,
        tenant: TenantId,
        reference: CreditRef,
        at: Timestamp,
    ) -> Result<bool, AppError> {
        let table = &mut self.state().credits;
        let Some(amount) = table.end(tenant, reference) else {
            return Ok(false);
        };
        let balance = table.balances.entry(tenant).or_default();
        *balance = credited(*balance, amount)?;
        table.record(LedgerEntry {
            tenant,
            kind: LedgerKind::Refund,
            amount,
            reference: Some(reference),
            actor: None,
            at,
        });
        Ok(true)
    }

    async fn ledger(
        &mut self,
        tenant: TenantId,
        page: &PageRequest,
    ) -> Result<Page<LedgerEntry>, AppError> {
        let entries: Vec<LedgerEntry> = self
            .state()
            .credits
            .ledger
            .iter()
            .rev()
            .filter(|e| e.tenant == tenant)
            .cloned()
            .collect();
        Ok(paginate(entries, page))
    }
}
