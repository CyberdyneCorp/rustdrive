//! `AuditAnchorRepo`: anchors of signed audit checkpoints (`audit_anchors`, migration 0903;
//! phase 6 decision C13), one per checkpoint, keyed by `(tenant_id, checkpoint_seq)`.
//!
//! The rows record what Rustdrive submitted; verification never relies on them (C14). The API
//! role reads `audit_checkpoints` (it has `SELECT`) for the newest signed checkpoint and never
//! writes the audit tables.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::AuditAnchorRepo;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_domain::{AnchorState, ArweaveId, AuditAnchor, TenantId, Timestamp, Winston};
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;

struct Row {
    tenant_id: Uuid,
    checkpoint_seq: i64,
    state: String,
    item_id: Option<String>,
    bundle_tx: Option<String>,
    cost: i64,
    submitted_at: Option<Timestamp>,
    confirmed_at: Option<Timestamp>,
}

impl TryFrom<Row> for AuditAnchor {
    type Error = AppError;

    fn try_from(row: Row) -> Result<Self, AppError> {
        let corrupt = |what: &str| AppError::internal(format!("audit anchor: bad {what}"));
        let id = |value: Option<String>| {
            value
                .map(ArweaveId::parse)
                .transpose()
                .map_err(|_| corrupt("item ID"))
        };
        Ok(AuditAnchor {
            tenant: TenantId::from_uuid(row.tenant_id),
            checkpoint_seq: row.checkpoint_seq,
            state: AnchorState::parse(&row.state).ok_or_else(|| corrupt("state"))?,
            item_id: id(row.item_id)?,
            bundle_tx: id(row.bundle_tx)?,
            cost: Winston::new(u64::try_from(row.cost).map_err(|_| corrupt("cost"))?),
            submitted_at: row.submitted_at,
            confirmed_at: row.confirmed_at,
        })
    }
}

fn cost(anchor: &AuditAnchor) -> Result<i64, AppError> {
    i64::try_from(anchor.cost.get()).map_err(|_| AppError::invalid("the cost is out of range"))
}

fn rows_into_anchors(rows: Vec<Row>) -> Result<Vec<AuditAnchor>, AppError> {
    rows.into_iter().map(TryInto::try_into).collect()
}

#[async_trait]
impl AuditAnchorRepo for PgTx {
    async fn insert(&mut self, anchor: &AuditAnchor) -> Result<bool, AppError> {
        let inserted = sqlx::query!(
            "INSERT INTO audit_anchors (tenant_id, checkpoint_seq, state, item_id, bundle_tx,
                                        cost, submitted_at, confirmed_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (tenant_id, checkpoint_seq) DO NOTHING",
            anchor.tenant.as_uuid(),
            anchor.checkpoint_seq,
            anchor.state.as_str(),
            anchor.item_id.as_ref().map(ArweaveId::as_str),
            anchor.bundle_tx.as_ref().map(ArweaveId::as_str),
            cost(anchor)?,
            anchor.submitted_at,
            anchor.confirmed_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(inserted.rows_affected() == 1)
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        seq: i64,
    ) -> Result<Option<AuditAnchor>, AppError> {
        let row = sqlx::query_as!(
            Row,
            "SELECT tenant_id, checkpoint_seq, state, item_id, bundle_tx, cost, submitted_at,
                    confirmed_at
             FROM audit_anchors WHERE tenant_id = $1 AND checkpoint_seq = $2
             FOR UPDATE",
            tenant.as_uuid(),
            seq,
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(TryInto::try_into).transpose()
    }

    async fn newest(&mut self, tenant: TenantId) -> Result<Option<AuditAnchor>, AppError> {
        let row = sqlx::query_as!(
            Row,
            "SELECT tenant_id, checkpoint_seq, state, item_id, bundle_tx, cost, submitted_at,
                    confirmed_at
             FROM audit_anchors WHERE tenant_id = $1
             ORDER BY checkpoint_seq DESC LIMIT 1",
            tenant.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(TryInto::try_into).transpose()
    }

    async fn update(&mut self, anchor: &AuditAnchor) -> Result<bool, AppError> {
        let updated = sqlx::query!(
            "UPDATE audit_anchors
             SET state = $3, item_id = $4, bundle_tx = $5, cost = $6, submitted_at = $7,
                 confirmed_at = $8
             WHERE tenant_id = $1 AND checkpoint_seq = $2",
            anchor.tenant.as_uuid(),
            anchor.checkpoint_seq,
            anchor.state.as_str(),
            anchor.item_id.as_ref().map(ArweaveId::as_str),
            anchor.bundle_tx.as_ref().map(ArweaveId::as_str),
            cost(anchor)?,
            anchor.submitted_at,
            anchor.confirmed_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(updated.rows_affected() == 1)
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        page: &PageRequest,
    ) -> Result<Page<AuditAnchor>, AppError> {
        let after = page
            .after
            .as_ref()
            .map(|c| c.0.parse::<i64>())
            .transpose()
            .map_err(|_| AppError::invalid("the page cursor is malformed"))?;
        let rows = sqlx::query_as!(
            Row,
            "SELECT tenant_id, checkpoint_seq, state, item_id, bundle_tx, cost, submitted_at,
                    confirmed_at
             FROM audit_anchors
             WHERE tenant_id = $1 AND ($2::bigint IS NULL OR checkpoint_seq < $2)
             ORDER BY checkpoint_seq DESC
             LIMIT $3",
            tenant.as_uuid(),
            after,
            i64::from(page.limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let mut anchors = rows_into_anchors(rows)?;
        let more = anchors.len() > page.limit_usize();
        anchors.truncate(page.limit_usize());
        let next = more
            .then(|| anchors.last())
            .flatten()
            .map(|a| PageCursor(a.checkpoint_seq.to_string()));
        Ok(Page {
            items: anchors,
            next,
        })
    }

    async fn newest_checkpoint(&mut self, tenant: TenantId) -> Result<Option<i64>, AppError> {
        sqlx::query_scalar!(
            "SELECT max(seq) FROM audit_checkpoints WHERE tenant_id = $1",
            tenant.as_uuid(),
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)
    }
}
