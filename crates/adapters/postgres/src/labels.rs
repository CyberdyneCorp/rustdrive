//! `LabelRepo`: the label catalog and the labels on nodes (`labels`, `node_labels`, migration
//! 0502). Names are unique per tenant on `lower(name)` (index `labels_name`); the catalog is
//! listed in that order, compared byte-wise like the cursor.

use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_application::ports::{DetachedNode, LabelRepo};
use rustdrive_application::{AppError, ErrorCode};
use rustdrive_domain::{
    DriveId, Label, LabelColor, LabelId, LabelName, NodeId, SubjectId, TenantId, Timestamp,
};
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;

struct LabelRow {
    tenant_id: Uuid,
    id: Uuid,
    name: String,
    color: String,
    created_by: String,
    created_at: Timestamp,
}

impl LabelRow {
    fn into_label(self) -> Result<Label, AppError> {
        Ok(Label {
            id: LabelId::from_uuid(self.id),
            tenant: TenantId::from_uuid(self.tenant_id),
            name: LabelName::parse(self.name).map_err(stored)?,
            color: LabelColor::parse(&self.color).map_err(stored)?,
            created_by: SubjectId::new(self.created_by),
            created_at: self.created_at,
        })
    }
}

/// A stored value the table's checks should have refused.
#[allow(
    clippy::needless_pass_by_value,
    reason = "shaped for `map_err(stored)`"
)]
fn stored(err: rustdrive_domain::DomainError) -> AppError {
    AppError::internal(format!("a stored label is invalid: {err}"))
}

/// The `labels_name` index: 409 `name_conflict`.
fn name_taken(err: sqlx::Error) -> AppError {
    match &err {
        sqlx::Error::Database(db) if db.is_unique_violation() => {
            AppError::new(ErrorCode::NameConflict, "a label with this name exists")
        }
        _ => db_err(err),
    }
}

/// A label or node gone while attaching (a concurrent deletion): 404.
fn reference_gone(err: sqlx::Error) -> AppError {
    match &err {
        sqlx::Error::Database(db) if db.is_foreign_key_violation() => AppError::not_found(),
        _ => db_err(err),
    }
}

/// `<id>|<lowercase name>`: the name is last.
fn cursor_of(label: &Label) -> PageCursor {
    PageCursor(format!("{}|{}", label.id, label.name.key()))
}

fn parse_cursor(cursor: &PageCursor) -> Result<(Uuid, String), AppError> {
    let bad = || AppError::invalid("the page cursor is malformed");
    let (id, key) = cursor.0.split_once('|').ok_or_else(bad)?;
    Ok((Uuid::parse_str(id).map_err(|_| bad())?, key.to_owned()))
}

fn labels(rows: Vec<LabelRow>) -> Result<Vec<Label>, AppError> {
    rows.into_iter().map(LabelRow::into_label).collect()
}

#[async_trait]
impl LabelRepo for PgTx {
    async fn create(&mut self, label: &Label) -> Result<(), AppError> {
        sqlx::query!(
            r#"INSERT INTO labels (tenant_id, id, name, color, created_by, created_at)
               VALUES ($1, $2, $3, $4, $5, $6)"#,
            label.tenant.as_uuid(),
            label.id.as_uuid(),
            label.name.as_str(),
            label.color.as_str(),
            label.created_by.as_str(),
            label.created_at,
        )
        .execute(self.conn())
        .await
        .map_err(name_taken)?;
        Ok(())
    }

    async fn get(&mut self, tenant: TenantId, id: LabelId) -> Result<Option<Label>, AppError> {
        let row = sqlx::query_as!(
            LabelRow,
            r#"SELECT tenant_id, id, name, color, created_by, created_at
               FROM labels WHERE tenant_id = $1 AND id = $2"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(LabelRow::into_label).transpose()
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: LabelId,
    ) -> Result<Option<Label>, AppError> {
        let row = sqlx::query_as!(
            LabelRow,
            r#"SELECT tenant_id, id, name, color, created_by, created_at
               FROM labels WHERE tenant_id = $1 AND id = $2
               FOR UPDATE"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(LabelRow::into_label).transpose()
    }

    async fn find_by_name(
        &mut self,
        tenant: TenantId,
        name: &LabelName,
    ) -> Result<Option<Label>, AppError> {
        let row = sqlx::query_as!(
            LabelRow,
            r#"SELECT tenant_id, id, name, color, created_by, created_at
               FROM labels WHERE tenant_id = $1 AND lower(name) = $2"#,
            tenant.as_uuid(),
            name.key(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(LabelRow::into_label).transpose()
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        page: &PageRequest,
    ) -> Result<Page<Label>, AppError> {
        let after = page.after.as_ref().map(parse_cursor).transpose()?;
        let (after_id, after_key) = after.map_or((None, None), |(id, key)| (Some(id), Some(key)));
        let rows = sqlx::query_as!(
            LabelRow,
            r#"SELECT tenant_id, id, name, color, created_by, created_at
               FROM labels
               WHERE tenant_id = $1
                 AND ($2::text IS NULL
                      OR (lower(name) COLLATE "C", id) > ($2::text COLLATE "C", $3::uuid))
               ORDER BY lower(name) COLLATE "C", id
               LIMIT $4"#,
            tenant.as_uuid(),
            after_key,
            after_id,
            i64::from(page.limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let mut items = labels(rows)?;
        let more = items.len() > page.limit_usize();
        items.truncate(page.limit_usize());
        let next = more.then(|| items.last().map(cursor_of)).flatten();
        Ok(Page { items, next })
    }

    async fn most_used(&mut self, tenant: TenantId, limit: u16) -> Result<Vec<Label>, AppError> {
        let rows = sqlx::query_as!(
            LabelRow,
            r#"SELECT l.tenant_id, l.id, l.name, l.color, l.created_by, l.created_at
               FROM labels l
               LEFT JOIN (SELECT label_id, count(*) AS uses FROM node_labels
                          WHERE tenant_id = $1 GROUP BY label_id) u ON u.label_id = l.id
               WHERE l.tenant_id = $1
               ORDER BY coalesce(u.uses, 0) DESC, l.id
               LIMIT $2"#,
            tenant.as_uuid(),
            i64::from(limit),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        labels(rows)
    }

    async fn update(&mut self, label: &Label) -> Result<bool, AppError> {
        let done = sqlx::query!(
            r#"UPDATE labels SET name = $3, color = $4 WHERE tenant_id = $1 AND id = $2"#,
            label.tenant.as_uuid(),
            label.id.as_uuid(),
            label.name.as_str(),
            label.color.as_str(),
        )
        .execute(self.conn())
        .await
        .map_err(name_taken)?;
        Ok(done.rows_affected() == 1)
    }

    async fn delete(
        &mut self,
        tenant: TenantId,
        id: LabelId,
    ) -> Result<Option<Vec<DetachedNode>>, AppError> {
        // Locking the label first makes a concurrent attach wait on its foreign-key check
        // and then fail, so no node gains the label after its nodes were read.
        let found = sqlx::query_scalar!(
            r#"SELECT id FROM labels WHERE tenant_id = $1 AND id = $2 FOR UPDATE"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        if found.is_none() {
            return Ok(None);
        }
        // Every node, quarantined and trashed ones included: each gets its event.
        let nodes = sqlx::query!(
            r#"DELETE FROM node_labels nl USING nodes n
               WHERE nl.tenant_id = $1 AND nl.label_id = $2
                 AND n.tenant_id = nl.tenant_id AND n.id = nl.node_id
               RETURNING nl.node_id, n.drive_id"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        sqlx::query!(
            r#"DELETE FROM labels WHERE tenant_id = $1 AND id = $2"#,
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        let detached = nodes.into_iter().map(|row| DetachedNode {
            node: NodeId::from_uuid(row.node_id),
            drive: DriveId::from_uuid(row.drive_id),
        });
        Ok(Some(detached.collect()))
    }

    async fn attach(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        label: LabelId,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<bool, AppError> {
        let done = sqlx::query!(
            r#"INSERT INTO node_labels (tenant_id, node_id, label_id, added_by, added_at)
               VALUES ($1, $2, $3, $4, $5)
               ON CONFLICT DO NOTHING"#,
            tenant.as_uuid(),
            node.as_uuid(),
            label.as_uuid(),
            by.as_str(),
            at,
        )
        .execute(self.conn())
        .await
        .map_err(reference_gone)?;
        Ok(done.rows_affected() == 1)
    }

    async fn detach(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        label: LabelId,
    ) -> Result<bool, AppError> {
        let done = sqlx::query!(
            r#"DELETE FROM node_labels
               WHERE tenant_id = $1 AND node_id = $2 AND label_id = $3"#,
            tenant.as_uuid(),
            node.as_uuid(),
            label.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() == 1)
    }

    async fn labels_of(
        &mut self,
        tenant: TenantId,
        nodes: &[NodeId],
    ) -> Result<BTreeMap<NodeId, Vec<Label>>, AppError> {
        let ids: Vec<Uuid> = nodes.iter().map(NodeId::as_uuid).collect();
        let rows = sqlx::query!(
            r#"SELECT nl.node_id, l.tenant_id, l.id, l.name, l.color, l.created_by, l.created_at
               FROM node_labels nl
               JOIN labels l ON l.tenant_id = nl.tenant_id AND l.id = nl.label_id
               WHERE nl.tenant_id = $1 AND nl.node_id = ANY($2)
               ORDER BY nl.node_id, lower(l.name) COLLATE "C", l.id"#,
            tenant.as_uuid(),
            &ids,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let mut out: BTreeMap<NodeId, Vec<Label>> = BTreeMap::new();
        for row in rows {
            let label = LabelRow {
                tenant_id: row.tenant_id,
                id: row.id,
                name: row.name,
                color: row.color,
                created_by: row.created_by,
                created_at: row.created_at,
            }
            .into_label()?;
            out.entry(NodeId::from_uuid(row.node_id))
                .or_default()
                .push(label);
        }
        Ok(out)
    }

    async fn copy_node(
        &mut self,
        tenant: TenantId,
        source: NodeId,
        copy: NodeId,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<(), AppError> {
        // Key-share locking each label waits for a concurrent deletion (which holds the label
        // `FOR UPDATE`) and then skips the label it removed, instead of failing the foreign-key
        // check and with it the whole copy.
        sqlx::query!(
            r#"WITH source AS (
                   SELECT nl.label_id
                   FROM node_labels nl
                   JOIN labels l ON l.tenant_id = nl.tenant_id AND l.id = nl.label_id
                   WHERE nl.tenant_id = $1 AND nl.node_id = $2
                   FOR KEY SHARE OF l
               )
               INSERT INTO node_labels (tenant_id, node_id, label_id, added_by, added_at)
               SELECT $1, $3, label_id, $4, $5 FROM source
               ON CONFLICT DO NOTHING"#,
            tenant.as_uuid(),
            source.as_uuid(),
            copy.as_uuid(),
            by.as_str(),
            at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }
}
