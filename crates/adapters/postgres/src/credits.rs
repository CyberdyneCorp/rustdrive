//! `CreditsRepo`: tenant credits in winston (`tenant_credits`, `credit_ledger`, migration 0901;
//! phase 6 decision C12).
//!
//! Every movement writes its ledger row in the caller's transaction. A reservation locks the
//! tenant's balance row (`SELECT .. FOR UPDATE`), so of two concurrent reservations that
//! together would overdraw, the second sees the first's balance and fails with 402
//! `insufficient_credits`. A settlement or refund ends the reservation once: the partial unique
//! index `credit_ledger_one_end` refuses a second end, which answers `false`. Amounts are
//! `bigint`: a value above `i64::MAX` is refused before it reaches the database.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::CreditsRepo;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_domain::{
    CreditRef, CreditRefKind, LedgerEntry, LedgerKind, SubjectId, TenantId, Timestamp, Winston,
};
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;

fn to_db(amount: Winston) -> Result<i64, AppError> {
    i64::try_from(amount.get()).map_err(|_| AppError::invalid("the amount is too large"))
}

fn from_db(amount: i64) -> Result<Winston, AppError> {
    u64::try_from(amount)
        .map(Winston::new)
        .map_err(|_| AppError::internal("a stored amount is negative"))
}

struct Row {
    id: i64,
    tenant_id: Uuid,
    kind: String,
    amount: i64,
    ref_kind: Option<String>,
    ref_id: Option<Uuid>,
    actor: Option<String>,
    at: Timestamp,
}

impl TryFrom<Row> for LedgerEntry {
    type Error = AppError;

    fn try_from(row: Row) -> Result<Self, AppError> {
        let corrupt = |what: &str| AppError::internal(format!("credit ledger: bad {what}"));
        let reference = match (row.ref_kind, row.ref_id) {
            (Some(kind), Some(id)) => Some(CreditRef {
                kind: CreditRefKind::parse(&kind).ok_or_else(|| corrupt("reference kind"))?,
                id,
            }),
            _ => None,
        };
        Ok(LedgerEntry {
            tenant: TenantId::from_uuid(row.tenant_id),
            kind: LedgerKind::parse(&row.kind).ok_or_else(|| corrupt("kind"))?,
            amount: from_db(row.amount)?,
            reference,
            actor: row.actor.map(SubjectId::new),
            at: row.at,
        })
    }
}

impl PgTx {
    /// The tenant's balance row, created at zero when missing, locked until the transaction
    /// ends.
    async fn lock_balance(&mut self, tenant: TenantId) -> Result<Winston, AppError> {
        sqlx::query!(
            "INSERT INTO tenant_credits (tenant_id) VALUES ($1) ON CONFLICT (tenant_id) DO NOTHING",
            tenant.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        let balance = sqlx::query_scalar!(
            "SELECT balance FROM tenant_credits WHERE tenant_id = $1 FOR UPDATE",
            tenant.as_uuid(),
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)?;
        from_db(balance)
    }

    async fn set_balance(
        &mut self,
        tenant: TenantId,
        balance: Winston,
        at: Timestamp,
    ) -> Result<(), AppError> {
        sqlx::query!(
            "UPDATE tenant_credits SET balance = $2, updated_at = $3 WHERE tenant_id = $1",
            tenant.as_uuid(),
            to_db(balance)?,
            at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn append_ledger(&mut self, entry: &LedgerEntry) -> Result<(), sqlx::Error> {
        let amount = i64::try_from(entry.amount.get()).unwrap_or(i64::MAX);
        sqlx::query!(
            "INSERT INTO credit_ledger (tenant_id, kind, amount, ref_kind, ref_id, actor, at)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
            entry.tenant.as_uuid(),
            entry.kind.as_str(),
            amount,
            entry.reference.map(|r| r.kind.as_str()),
            entry.reference.map(|r| r.id),
            entry.actor.as_ref().map(SubjectId::as_str),
            entry.at,
        )
        .execute(self.conn())
        .await?;
        Ok(())
    }

    /// The open reservation of `reference`: its amount, if it exists and has not ended.
    async fn open_reservation(
        &mut self,
        tenant: TenantId,
        reference: CreditRef,
    ) -> Result<Option<Winston>, AppError> {
        let amount = sqlx::query_scalar!(
            "SELECT r.amount FROM credit_ledger r
             WHERE r.tenant_id = $1 AND r.ref_kind = $2 AND r.ref_id = $3 AND r.kind = 'reserve'
               AND NOT EXISTS (
                   SELECT 1 FROM credit_ledger e
                   WHERE e.tenant_id = r.tenant_id AND e.ref_kind = r.ref_kind
                     AND e.ref_id = r.ref_id AND e.kind IN ('settle', 'refund'))",
            tenant.as_uuid(),
            reference.kind.as_str(),
            reference.id,
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        amount.map(from_db).transpose()
    }

    /// Ends `reference`'s reservation with `kind`; returns its amount, or `None` when it has no
    /// open reservation.
    async fn end_reservation(
        &mut self,
        tenant: TenantId,
        reference: CreditRef,
        kind: LedgerKind,
        at: Timestamp,
    ) -> Result<Option<Winston>, AppError> {
        // Locks the balance first, so a settle and a refund of one reference serialize.
        let balance = self.lock_balance(tenant).await?;
        let Some(amount) = self.open_reservation(tenant, reference).await? else {
            return Ok(None);
        };
        let entry = LedgerEntry {
            tenant,
            kind,
            amount,
            reference: Some(reference),
            actor: None,
            at,
        };
        self.append_ledger(&entry).await.map_err(db_err)?;
        if kind == LedgerKind::Refund {
            let back = balance
                .checked_add(amount)
                .ok_or_else(|| AppError::invalid("the balance would overflow"))?;
            self.set_balance(tenant, back, at).await?;
        }
        Ok(Some(amount))
    }
}

#[async_trait]
impl CreditsRepo for PgTx {
    async fn balance(&mut self, tenant: TenantId) -> Result<Winston, AppError> {
        let balance = sqlx::query_scalar!(
            "SELECT balance FROM tenant_credits WHERE tenant_id = $1",
            tenant.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        balance.map_or(Ok(Winston::ZERO), from_db)
    }

    async fn grant(
        &mut self,
        tenant: TenantId,
        amount: Winston,
        actor: &SubjectId,
        at: Timestamp,
    ) -> Result<Winston, AppError> {
        to_db(amount)?;
        let balance = self.lock_balance(tenant).await?;
        let total = balance
            .checked_add(amount)
            .filter(|t| i64::try_from(t.get()).is_ok())
            .ok_or_else(|| AppError::invalid("the balance would overflow"))?;
        self.set_balance(tenant, total, at).await?;
        let entry = LedgerEntry {
            tenant,
            kind: LedgerKind::Grant,
            amount,
            reference: None,
            actor: Some(actor.clone()),
            at,
        };
        self.append_ledger(&entry).await.map_err(db_err)?;
        Ok(total)
    }

    async fn reserve(
        &mut self,
        tenant: TenantId,
        amount: Winston,
        reference: CreditRef,
        actor: Option<&SubjectId>,
        at: Timestamp,
    ) -> Result<Winston, AppError> {
        to_db(amount)?;
        let balance = self.lock_balance(tenant).await?;
        let left = balance
            .checked_sub(amount)
            .ok_or_else(|| AppError::insufficient_credits(balance, amount))?;
        let entry = LedgerEntry {
            tenant,
            kind: LedgerKind::Reserve,
            amount,
            reference: Some(reference),
            actor: actor.cloned(),
            at,
        };
        match self.append_ledger(&entry).await {
            Err(sqlx::Error::Database(db)) if db.is_unique_violation() => {
                return Err(AppError::conflict("this upload already has a reservation"));
            }
            other => other.map_err(db_err)?,
        }
        self.set_balance(tenant, left, at).await?;
        Ok(left)
    }

    async fn settle(
        &mut self,
        tenant: TenantId,
        reference: CreditRef,
        at: Timestamp,
    ) -> Result<bool, AppError> {
        let ended = self
            .end_reservation(tenant, reference, LedgerKind::Settle, at)
            .await?;
        Ok(ended.is_some())
    }

    async fn refund(
        &mut self,
        tenant: TenantId,
        reference: CreditRef,
        at: Timestamp,
    ) -> Result<bool, AppError> {
        let ended = self
            .end_reservation(tenant, reference, LedgerKind::Refund, at)
            .await?;
        Ok(ended.is_some())
    }

    async fn ledger(
        &mut self,
        tenant: TenantId,
        page: &PageRequest,
    ) -> Result<Page<LedgerEntry>, AppError> {
        let before = match &page.after {
            Some(cursor) => Some(
                cursor
                    .0
                    .parse::<i64>()
                    .map_err(|_| AppError::invalid("invalid page token"))?,
            ),
            None => None,
        };
        let limit = i64::from(page.limit) + 1;
        let rows = sqlx::query_as!(
            Row,
            "SELECT id, tenant_id, kind, amount, ref_kind, ref_id, actor, at FROM credit_ledger
             WHERE tenant_id = $1 AND ($2::bigint IS NULL OR id < $2)
             ORDER BY id DESC LIMIT $3",
            tenant.as_uuid(),
            before,
            limit,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let more = rows.len() > page.limit_usize();
        let rows: Vec<Row> = rows.into_iter().take(page.limit_usize()).collect();
        let next = more
            .then(|| rows.last().map(|r| PageCursor(r.id.to_string())))
            .flatten();
        let items = rows
            .into_iter()
            .map(LedgerEntry::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Page { items, next })
    }
}
