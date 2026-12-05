//! `AnnotationRepo`: anchored annotations in `annotations` (design D-3.5). They go with their
//! file (`ON DELETE CASCADE`) and outlive any version: `version_id` has no foreign key.
//!
//! Lists page oldest first by `(created_at, id)`; the cursor is the last pair returned.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_application::ports::{AnnotationFilter, AnnotationRepo};
use rustdrive_domain::{
    Anchor, Annotation, AnnotationBody, AnnotationId, NodeId, Resolution, SubjectId, TenantId,
    VersionId,
};
use serde_json::Value;
use sqlx::types::Uuid;
use sqlx::types::time::OffsetDateTime;

use crate::error::db_err;
use crate::nodes::{parse_time_cursor, time_cursor};
use crate::tx::PgTx;

/// An `annotations` row as stored.
struct AnnotationRow {
    tenant_id: Uuid,
    id: Uuid,
    node_id: Uuid,
    version_id: Uuid,
    anchor: Value,
    body: Value,
    author: String,
    created_at: OffsetDateTime,
    edited_at: Option<OffsetDateTime>,
    resolved_by: Option<String>,
    resolved_at: Option<OffsetDateTime>,
}

fn corrupt(what: &'static str) -> AppError {
    AppError::internal(format!("annotations row has an invalid {what}"))
}

impl TryFrom<AnnotationRow> for Annotation {
    type Error = AppError;

    fn try_from(row: AnnotationRow) -> Result<Self, AppError> {
        let resolution = match (row.resolved_by, row.resolved_at) {
            (Some(by), Some(at)) => Some(Resolution {
                by: SubjectId::new(by),
                at,
            }),
            _ => None,
        };
        Ok(Annotation {
            id: AnnotationId::from_uuid(row.id),
            tenant: TenantId::from_uuid(row.tenant_id),
            node: NodeId::from_uuid(row.node_id),
            version: VersionId::from_uuid(row.version_id),
            anchor: Anchor::parse(&row.anchor).map_err(|_| corrupt("anchor"))?,
            body: AnnotationBody::parse(row.body).map_err(|_| corrupt("body"))?,
            author: SubjectId::new(row.author),
            created_at: row.created_at,
            edited_at: row.edited_at,
            resolution,
        })
    }
}

fn into_annotations(rows: Vec<AnnotationRow>) -> Result<Vec<Annotation>, AppError> {
    rows.into_iter().map(Annotation::try_from).collect()
}

fn resolved_by(a: &Annotation) -> Option<&str> {
    a.resolution.as_ref().map(|r| r.by.as_str())
}

fn resolved_at(a: &Annotation) -> Option<OffsetDateTime> {
    a.resolution.as_ref().map(|r| r.at)
}

#[async_trait]
impl AnnotationRepo for PgTx {
    async fn insert(&mut self, a: &Annotation) -> Result<(), AppError> {
        sqlx::query!(
            r#"INSERT INTO annotations (tenant_id, id, node_id, version_id, anchor, body, author,
                                        created_at, edited_at, resolved_by, resolved_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)"#,
            a.tenant.as_uuid(),
            a.id.as_uuid(),
            a.node.as_uuid(),
            a.version.as_uuid(),
            a.anchor.to_json(),
            Value::Object(a.body.as_map().clone()),
            a.author.as_str(),
            a.created_at,
            a.edited_at,
            resolved_by(a),
            resolved_at(a),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        id: AnnotationId,
    ) -> Result<Option<Annotation>, AppError> {
        let row = sqlx::query_as!(
            AnnotationRow,
            r#"SELECT tenant_id, id, node_id, version_id, anchor, body, author, created_at,
                      edited_at, resolved_by, resolved_at
               FROM annotations WHERE tenant_id = $1 AND node_id = $2 AND id = $3"#,
            tenant.as_uuid(),
            node.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(Annotation::try_from).transpose()
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        filter: AnnotationFilter,
        page: &PageRequest,
    ) -> Result<Page<Annotation>, AppError> {
        let (at, after) = match &page.after {
            Some(cursor) => {
                let (at, id) = parse_time_cursor(cursor)?;
                (Some(at), Some(id))
            }
            None => (None, None),
        };
        let rows = sqlx::query_as!(
            AnnotationRow,
            r#"SELECT tenant_id, id, node_id, version_id, anchor, body, author, created_at,
                      edited_at, resolved_by, resolved_at
               FROM annotations
               WHERE tenant_id = $1 AND node_id = $2
                 AND ($3::uuid IS NULL OR version_id = $3)
                 AND ($4::bool IS NULL OR (resolved_at IS NOT NULL) = $4)
                 AND ($5::timestamptz IS NULL OR (created_at, id) > ($5, $6))
               ORDER BY created_at, id
               LIMIT $7"#,
            tenant.as_uuid(),
            node.as_uuid(),
            filter.version.map(|v| v.as_uuid()),
            filter.resolved,
            at,
            after,
            i64::from(page.limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let mut items = into_annotations(rows)?;
        let more = items.len() > page.limit_usize();
        items.truncate(page.limit_usize());
        let next = items
            .last()
            .filter(|_| more)
            .map(|a| PageCursor(time_cursor(a.created_at, a.id.as_uuid())));
        Ok(Page { items, next })
    }

    async fn update(&mut self, a: &Annotation) -> Result<bool, AppError> {
        let done = sqlx::query!(
            r#"UPDATE annotations
               SET body = $4, edited_at = $5, resolved_by = $6, resolved_at = $7
               WHERE tenant_id = $1 AND node_id = $2 AND id = $3"#,
            a.tenant.as_uuid(),
            a.node.as_uuid(),
            a.id.as_uuid(),
            Value::Object(a.body.as_map().clone()),
            a.edited_at,
            resolved_by(a),
            resolved_at(a),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() > 0)
    }

    async fn delete(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        id: AnnotationId,
    ) -> Result<bool, AppError> {
        let done = sqlx::query!(
            "DELETE FROM annotations WHERE tenant_id = $1 AND node_id = $2 AND id = $3",
            tenant.as_uuid(),
            node.as_uuid(),
            id.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() > 0)
    }
}
