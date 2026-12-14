//! `StarRepo`: per-user stars in `node_stars` (decision A11). Stars go with their node
//! (`ON DELETE CASCADE`).

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::StarRepo;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_domain::{NodeId, SubjectId, TenantId};
use uuid::Uuid;

use crate::error::db_err;
use crate::nodes::{parse_time_cursor, time_cursor};
use crate::tx::PgTx;

#[async_trait]
impl StarRepo for PgTx {
    async fn set(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        node: NodeId,
        starred: bool,
    ) -> Result<bool, AppError> {
        let done = if starred {
            sqlx::query!(
                r#"INSERT INTO node_stars (tenant_id, subject_id, node_id)
                   VALUES ($1, $2, $3)
                   ON CONFLICT DO NOTHING"#,
                tenant.as_uuid(),
                subject.as_str(),
                node.as_uuid(),
            )
            .execute(self.conn())
            .await
        } else {
            sqlx::query!(
                "DELETE FROM node_stars WHERE tenant_id = $1 AND subject_id = $2 AND node_id = $3",
                tenant.as_uuid(),
                subject.as_str(),
                node.as_uuid(),
            )
            .execute(self.conn())
            .await
        };
        Ok(done.map_err(db_err)?.rows_affected() > 0)
    }

    async fn starred_among(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        nodes: &[NodeId],
    ) -> Result<Vec<NodeId>, AppError> {
        let ids: Vec<Uuid> = nodes.iter().map(NodeId::as_uuid).collect();
        let starred = sqlx::query_scalar!(
            r#"SELECT node_id FROM node_stars
               WHERE tenant_id = $1 AND subject_id = $2 AND node_id = ANY($3)"#,
            tenant.as_uuid(),
            subject.as_str(),
            &ids,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(starred.into_iter().map(NodeId::from_uuid).collect())
    }

    async fn starred_by_anyone(
        &mut self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<bool, AppError> {
        sqlx::query_scalar!(
            r#"SELECT EXISTS (SELECT 1 FROM node_stars
                              WHERE tenant_id = $1 AND node_id = $2) AS "starred!""#,
            tenant.as_uuid(),
            node.as_uuid(),
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        subject: &SubjectId,
        page: &PageRequest,
    ) -> Result<Page<NodeId>, AppError> {
        let (at, after) = match &page.after {
            Some(cursor) => {
                let (at, id) = parse_time_cursor(cursor)?;
                (Some(at), Some(id))
            }
            None => (None, None),
        };
        let mut rows = sqlx::query!(
            r#"SELECT node_id, starred_at FROM node_stars
               WHERE tenant_id = $1 AND subject_id = $2
                 AND ($3::timestamptz IS NULL OR (starred_at, node_id) < ($3, $4))
               ORDER BY starred_at DESC, node_id DESC
               LIMIT $5"#,
            tenant.as_uuid(),
            subject.as_str(),
            at,
            after,
            i64::from(page.limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let more = rows.len() > page.limit_usize();
        rows.truncate(page.limit_usize());
        let next = rows
            .last()
            .filter(|_| more)
            .map(|r| PageCursor(time_cursor(r.starred_at, r.node_id)));
        Ok(Page {
            items: rows
                .into_iter()
                .map(|r| NodeId::from_uuid(r.node_id))
                .collect(),
            next,
        })
    }
}
