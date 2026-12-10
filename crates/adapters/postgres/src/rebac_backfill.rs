//! `RebacBackfillRepo`: progress (`rebac_backfill_progress`) and the page reads of the
//! one-off `rebac_backfill` job. Page reads lock their rows `FOR SHARE`, so a concurrent move
//! or membership change, which locks them `FOR UPDATE`, is ordered before or after the page.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::{
    BackfillProgress, BackfillStep, DriveRepo, NodeLink, RebacBackfillRepo,
};
use rustdrive_domain::{Drive, DriveId, NodeId, TenantId};
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;

struct LinkRow {
    id: Uuid,
    drive_id: Uuid,
    parent_id: Option<Uuid>,
    kind: String,
}

#[async_trait]
impl RebacBackfillRepo for PgTx {
    /// Only tenants `active` on this shard (phase 8, T5; see `residency.rs`).
    async fn tenants_pending(
        &mut self,
        step: BackfillStep,
        limit: u16,
    ) -> Result<Vec<TenantId>, AppError> {
        let ids = sqlx::query_scalar!(
            r#"SELECT t.id FROM tenants t
               LEFT JOIN rebac_backfill_progress p ON p.tenant_id = t.id AND p.step = $1
               WHERE p.done IS NOT TRUE
                 AND t.id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')
               ORDER BY t.id LIMIT $2"#,
            step.as_str(),
            i64::from(limit.max(1)),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(ids.into_iter().map(TenantId::from_uuid).collect())
    }

    async fn progress(
        &mut self,
        tenant: TenantId,
        step: BackfillStep,
    ) -> Result<BackfillProgress, AppError> {
        let row = sqlx::query!(
            r#"SELECT after_id, done FROM rebac_backfill_progress
               WHERE tenant_id = $1 AND step = $2"#,
            tenant.as_uuid(),
            step.as_str(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        Ok(row
            .map(|r| BackfillProgress {
                after: r.after_id,
                done: r.done,
            })
            .unwrap_or_default())
    }

    async fn save_progress(
        &mut self,
        tenant: TenantId,
        step: BackfillStep,
        progress: BackfillProgress,
    ) -> Result<(), AppError> {
        sqlx::query!(
            r#"INSERT INTO rebac_backfill_progress (tenant_id, step, after_id, done)
               VALUES ($1, $2, $3, $4)
               ON CONFLICT (tenant_id, step)
               DO UPDATE SET after_id = EXCLUDED.after_id, done = EXCLUDED.done,
                             updated_at = now()"#,
            tenant.as_uuid(),
            step.as_str(),
            progress.after,
            progress.done,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn drives_after(
        &mut self,
        tenant: TenantId,
        after: Option<DriveId>,
        limit: u16,
    ) -> Result<Vec<Drive>, AppError> {
        let ids = sqlx::query_scalar!(
            r#"SELECT id FROM drives
               WHERE tenant_id = $1 AND ($2::uuid IS NULL OR id > $2)
               ORDER BY id LIMIT $3 FOR SHARE"#,
            tenant.as_uuid(),
            after.map(|d| d.as_uuid()),
            i64::from(limit.max(1)),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let mut drives = Vec::with_capacity(ids.len());
        for id in ids {
            let drive = DriveRepo::get(self, tenant, DriveId::from_uuid(id)).await?;
            drives.push(drive.ok_or_else(|| AppError::internal("a locked drive vanished"))?);
        }
        Ok(drives)
    }

    async fn nodes_after(
        &mut self,
        tenant: TenantId,
        after: Option<NodeId>,
        limit: u16,
    ) -> Result<Vec<NodeLink>, AppError> {
        let rows = sqlx::query_as!(
            LinkRow,
            r#"SELECT id, drive_id, parent_id, kind FROM nodes
               WHERE tenant_id = $1 AND ($2::uuid IS NULL OR id > $2)
               ORDER BY id LIMIT $3 FOR SHARE"#,
            tenant.as_uuid(),
            after.map(|n| n.as_uuid()),
            i64::from(limit.max(1)),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(rows
            .into_iter()
            .map(|r| NodeLink {
                tenant,
                id: NodeId::from_uuid(r.id),
                drive: DriveId::from_uuid(r.drive_id),
                parent: r.parent_id.map(NodeId::from_uuid),
                folder: r.kind == "folder",
            })
            .collect())
    }
}
