//! `RetentionDue`: what the retention policies make due (retention R2, R4, R17), through the
//! functions of migration 1406. The listings leave out preserved content with the functions of
//! 1401, asked only for a tenant that has something to preserve.
//!
//! The cross-tenant lists read only tenants `active` on this shard (phase 8, T5; `residency.rs`).

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::{
    DueContent, ExpiredTrash, PrunableFiles, RetentionDue, TrashRule,
};
use rustdrive_domain::retention::PolicyScope;
use rustdrive_domain::{NodeId, TenantId, Timestamp, Version};
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;
use crate::versions_read::VersionRow;

fn unsigned(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

#[async_trait]
impl RetentionDue for PgTx {
    async fn database_time(&mut self) -> Result<Timestamp, AppError> {
        sqlx::query_scalar!(r#"SELECT clock_timestamp() AS "now!""#)
            .fetch_one(self.conn())
            .await
            .map_err(db_err)
    }

    async fn active_holds(&mut self) -> Result<u64, AppError> {
        let holds = sqlx::query_scalar!(
            r#"SELECT count(*) AS "holds!" FROM legal_holds
               WHERE released_at IS NULL
                 AND tenant_id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')"#
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)?;
        Ok(unsigned(holds))
    }

    /// Walks the index `nodes_purging`.
    async fn purging_nodes(
        &mut self,
        after: Option<(TenantId, NodeId)>,
        limit: u16,
    ) -> Result<Vec<(TenantId, NodeId)>, AppError> {
        let (tenant, node) = after.map_or((Uuid::nil(), Uuid::nil()), |(t, n)| {
            (t.as_uuid(), n.as_uuid())
        });
        let rows = sqlx::query!(
            r#"SELECT tenant_id, id FROM nodes
               WHERE purging AND (tenant_id, id) > ($1, $2)
                 AND tenant_id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')
                 AND NOT (rustdrive_tenant_preserved(tenant_id, rustdrive_release_grace())
                          AND rustdrive_subtree_preserved(tenant_id, id,
                                                          rustdrive_release_grace()))
               ORDER BY tenant_id, id
               LIMIT $3"#,
            tenant,
            node,
            i64::from(limit),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(rows
            .into_iter()
            .map(|r| (TenantId::from_uuid(r.tenant_id), NodeId::from_uuid(r.id)))
            .collect())
    }

    /// Walks the index `nodes_trash_expiry` up to the shortest period in force on the shard,
    /// then judges each item by its own.
    async fn expired_trash(
        &mut self,
        rule: TrashRule,
        after: Option<ExpiredTrash>,
        limit: u16,
    ) -> Result<Vec<ExpiredTrash>, AppError> {
        let rows = sqlx::query!(
            r#"SELECT n.tenant_id, n.id, n.trashed_at AS "trashed_at!" FROM nodes n
               WHERE n.trash_root_id = n.id AND NOT n.purging
                 AND n.trashed_at < $1::timestamptz - make_interval(secs => least($2::float8,
                         (SELECT min(p.trash_days) * 86400::float8 FROM retention_policies p
                          WHERE p.cancelled_at IS NULL AND p.effective_at <= $1)))
                 AND ($3::timestamptz IS NULL
                      OR (n.trashed_at >= $3 AND (n.trashed_at, n.tenant_id, n.id) > ($3, $4, $5)))
                 AND n.tenant_id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')
                 AND rustdrive_trash_expired(n.tenant_id, n.id, n.path, n.trashed_at, $1, $2)
                 AND NOT (rustdrive_tenant_preserved(n.tenant_id, rustdrive_release_grace())
                          AND rustdrive_subtree_preserved(n.tenant_id, n.id,
                                                          rustdrive_release_grace()))
               ORDER BY n.trashed_at, n.tenant_id, n.id
               LIMIT $6"#,
            rule.at,
            rule.installation.as_secs_f64(),
            after.map(|a| a.trashed_at),
            after.map_or(Uuid::nil(), |a| a.tenant.as_uuid()),
            after.map_or(Uuid::nil(), |a| a.node.as_uuid()),
            i64::from(limit),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(rows
            .into_iter()
            .map(|r| ExpiredTrash {
                trashed_at: r.trashed_at,
                tenant: TenantId::from_uuid(r.tenant_id),
                node: NodeId::from_uuid(r.id),
            })
            .collect())
    }

    async fn trash_expired(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        rule: TrashRule,
    ) -> Result<bool, AppError> {
        let expired = sqlx::query_scalar!(
            r#"SELECT rustdrive_trash_expired(tenant_id, id, path, trashed_at, $3, $4)
                      AS "expired!"
               FROM nodes WHERE tenant_id = $1 AND id = $2 AND trash_root_id = id"#,
            tenant.as_uuid(),
            node.as_uuid(),
            rule.at,
            rule.installation.as_secs_f64(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        Ok(expired.unwrap_or(false))
    }

    async fn tenants_with_version_rules(
        &mut self,
        at: Timestamp,
    ) -> Result<Vec<TenantId>, AppError> {
        let tenants = sqlx::query_scalar!(
            "SELECT DISTINCT tenant_id FROM retention_policies
             WHERE cancelled_at IS NULL AND effective_at <= $1
               AND (version_keep_last IS NOT NULL OR version_keep_days IS NOT NULL)
               AND tenant_id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')
             ORDER BY tenant_id",
            at,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(tenants.into_iter().map(TenantId::from_uuid).collect())
    }

    /// Walks the index `versions_replaced` (1407).
    async fn prunable_files(
        &mut self,
        tenant: TenantId,
        at: Timestamp,
        after: Option<NodeId>,
        limit: u16,
    ) -> Result<PrunableFiles, AppError> {
        let files = sqlx::query!(
            r#"WITH files AS MATERIALIZED (
                   SELECT DISTINCT node_id FROM versions
                   WHERE tenant_id = $1 AND number > 1 AND node_id > $2
                   ORDER BY node_id LIMIT $4
               )
               SELECT node_id,
                      EXISTS (SELECT 1 FROM rustdrive_due_versions($1, node_id, $3, true))
                          AS "due!"
               FROM files ORDER BY node_id"#,
            tenant.as_uuid(),
            after.map_or(Uuid::nil(), |n| n.as_uuid()),
            at,
            i64::from(limit),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let full = files.len() == usize::from(limit);
        let last = files.last().map(|f| NodeId::from_uuid(f.node_id));
        Ok(PrunableFiles {
            next: last.filter(|_| full),
            due: files
                .into_iter()
                .filter(|f| f.due)
                .map(|f| NodeId::from_uuid(f.node_id))
                .collect(),
        })
    }

    async fn due_versions(
        &mut self,
        tenant: TenantId,
        file: NodeId,
        at: Timestamp,
        limit: u16,
    ) -> Result<Vec<Version>, AppError> {
        let rows = sqlx::query_as!(
            VersionRow,
            "SELECT v.tenant_id, v.id, v.node_id, v.number, v.blob_id, v.size, v.mime_type,
                    v.label, v.keep_forever, v.created_by, v.created_at
             FROM rustdrive_due_versions($1, $2, $3, true) AS due (id)
             JOIN versions v ON v.tenant_id = $1 AND v.id = due.id
             ORDER BY v.number LIMIT $4",
            tenant.as_uuid(),
            file.as_uuid(),
            at,
            i64::from(limit),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        rows.into_iter().map(Version::try_from).collect()
    }

    /// A trash item counts when it is in the scope or the scope's folder is in it.
    async fn due_content(
        &mut self,
        tenant: TenantId,
        scope: PolicyScope,
        rule: TrashRule,
    ) -> Result<DueContent, AppError> {
        let folder = scope.folder().map(|n| n.as_uuid());
        let trash = sqlx::query!(
            r#"WITH place AS (SELECT path FROM nodes WHERE tenant_id = $1 AND id = $2),
                    due AS MATERIALIZED (
                        SELECT n.id FROM nodes n
                        WHERE n.tenant_id = $1 AND n.trash_root_id = n.id AND NOT n.purging
                          AND ($2::uuid IS NULL OR EXISTS (
                              SELECT 1 FROM place
                              WHERE n.path <@ place.path OR place.path <@ n.path))
                          AND rustdrive_trash_expired($1, n.id, n.path, n.trashed_at, $3, $4)
                    )
               SELECT (SELECT count(*) FROM due) AS "items!",
                      (SELECT coalesce(sum(v.size), 0)::bigint
                       FROM due
                       JOIN nodes n ON n.tenant_id = $1 AND n.trash_root_id = due.id
                       JOIN versions v ON v.tenant_id = $1 AND v.node_id = n.id) AS "bytes!""#,
            tenant.as_uuid(),
            folder,
            rule.at,
            rule.installation.as_secs_f64(),
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)?;
        let versions = sqlx::query!(
            r#"WITH files AS MATERIALIZED (
                   SELECT DISTINCT node_id FROM versions WHERE tenant_id = $1 AND number > 1
               )
               SELECT count(*) AS "count!", coalesce(sum(v.size), 0)::bigint AS "bytes!"
               FROM files f
               JOIN nodes n ON n.tenant_id = $1 AND n.id = f.node_id
               CROSS JOIN LATERAL rustdrive_due_versions($1, f.node_id, $3, false) AS due (id)
               JOIN versions v ON v.tenant_id = $1 AND v.id = due.id
               WHERE $2::uuid IS NULL
                  OR n.path <@ (SELECT path FROM nodes WHERE tenant_id = $1 AND id = $2)"#,
            tenant.as_uuid(),
            folder,
            rule.at,
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)?;
        Ok(DueContent {
            trashed_items: unsigned(trash.items),
            trashed_bytes: unsigned(trash.bytes),
            versions: unsigned(versions.count),
            version_bytes: unsigned(versions.bytes),
        })
    }
}
