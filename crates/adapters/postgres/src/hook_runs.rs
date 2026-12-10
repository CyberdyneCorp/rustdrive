//! `HookRunRepo`: the record of hook runs (`hook_runs`, migration 0801; phase 5 decisions C15,
//! C18 and C20).

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::HookRunRepo;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_domain::{
    HookBindingId, HookComponentId, HookRunId, HookRunRecord, HookTrigger, NodeId, RunOutcome,
    TenantId, Timestamp, VersionId,
};
use uuid::Uuid;

use crate::error::db_err;
use crate::nodes::parse_time_cursor;
use crate::tx::PgTx;

struct RunRow {
    tenant_id: Uuid,
    id: Uuid,
    binding_id: Option<Uuid>,
    component_id: Uuid,
    trigger: String,
    node_id: Option<Uuid>,
    version_id: Option<Uuid>,
    outcome: String,
    reason: Option<String>,
    fuel: i64,
    duration_ms: i64,
    error: Option<String>,
    created_at: Timestamp,
}

impl RunRow {
    fn into_run(self) -> Result<HookRunRecord, AppError> {
        let bad = |what: &str| AppError::internal(format!("stored hook run: bad {what}"));
        Ok(HookRunRecord {
            id: HookRunId::from_uuid(self.id),
            tenant: TenantId::from_uuid(self.tenant_id),
            binding: self.binding_id.map(HookBindingId::from_uuid),
            component: HookComponentId::from_uuid(self.component_id),
            trigger: HookTrigger::parse(&self.trigger).ok_or_else(|| bad("trigger"))?,
            node: self.node_id.map(NodeId::from_uuid),
            version: self.version_id.map(VersionId::from_uuid),
            outcome: RunOutcome::parse(&self.outcome).ok_or_else(|| bad("outcome"))?,
            reason: self.reason,
            fuel: u64::try_from(self.fuel).map_err(|_| bad("fuel"))?,
            duration_ms: u64::try_from(self.duration_ms).map_err(|_| bad("duration"))?,
            error: self.error,
            at: self.created_at,
        })
    }
}

/// The list cursor: `<created_at micros>|<run ID>`, newest first.
fn cursor(run: &HookRunRecord) -> PageCursor {
    let micros = run.at.unix_timestamp_nanos() / 1000;
    PageCursor(format!("{micros}|{}", run.id))
}

/// A counter as stored; values past `i64::MAX` are capped.
fn counter(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

#[async_trait]
impl HookRunRepo for PgTx {
    async fn insert(&mut self, run: &HookRunRecord) -> Result<(), AppError> {
        sqlx::query!(
            "INSERT INTO hook_runs
                 (tenant_id, id, binding_id, component_id, trigger, node_id, version_id,
                  outcome, reason, fuel, duration_ms, error, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
            run.tenant.as_uuid(),
            run.id.as_uuid(),
            run.binding.as_ref().map(HookBindingId::as_uuid),
            run.component.as_uuid(),
            run.trigger.as_str(),
            run.node.as_ref().map(NodeId::as_uuid),
            run.version.as_ref().map(VersionId::as_uuid),
            run.outcome.as_str(),
            run.reason.as_deref(),
            counter(run.fuel),
            counter(run.duration_ms),
            run.error.as_deref(),
            run.at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        component: HookComponentId,
        page: &PageRequest,
    ) -> Result<Page<HookRunRecord>, AppError> {
        let after = page.after.as_ref().map(parse_time_cursor).transpose()?;
        let rows = sqlx::query_as!(
            RunRow,
            r#"SELECT tenant_id, id, binding_id, component_id, trigger, node_id, version_id,
                      outcome, reason, fuel, duration_ms, error, created_at
               FROM hook_runs
               WHERE tenant_id = $1 AND component_id = $2
                 AND ($3::timestamptz IS NULL OR (created_at, id) < ($3, $4::uuid))
               ORDER BY created_at DESC, id DESC
               LIMIT $5"#,
            tenant.as_uuid(),
            component.as_uuid(),
            after.map(|a| a.0),
            after.map(|a| a.1),
            i64::from(page.limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let mut items = rows
            .into_iter()
            .map(RunRow::into_run)
            .collect::<Result<Vec<_>, _>>()?;
        let more = items.len() > page.limit_usize();
        items.truncate(page.limit_usize());
        let next = more.then(|| items.last().map(cursor)).flatten();
        Ok(Page { items, next })
    }

    async fn completed(
        &mut self,
        tenant: TenantId,
        version: VersionId,
        binding: HookBindingId,
    ) -> Result<bool, AppError> {
        let exists = sqlx::query_scalar!(
            r#"SELECT EXISTS (
                   SELECT 1 FROM hook_runs
                   WHERE tenant_id = $1 AND version_id = $2 AND binding_id = $3
                     AND outcome = 'completed'
               ) AS "exists!""#,
            tenant.as_uuid(),
            version.as_uuid(),
            binding.as_uuid(),
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)?;
        Ok(exists)
    }

    /// Only tenants `active` on this shard, through the tenant gate (phase 8, T5; see
    /// `residency.rs`).
    async fn delete_before(&mut self, before: Timestamp, limit: u32) -> Result<u64, AppError> {
        let deleted = sqlx::query!(
            "DELETE FROM hook_runs
             WHERE (tenant_id, id) IN (
                 SELECT p.tenant_id, p.id FROM (
                     SELECT tenant_id, id FROM hook_runs
                     WHERE created_at < $1
                       AND tenant_id IN (SELECT tenant_id FROM tenant_residency
                                         WHERE state = 'active')
                     ORDER BY created_at
                     LIMIT $2
                     FOR UPDATE SKIP LOCKED) p
                 WHERE rustdrive_gate_tenant(p.tenant_id, false)
             )",
            before,
            i64::from(limit),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(deleted.rows_affected())
    }
}
