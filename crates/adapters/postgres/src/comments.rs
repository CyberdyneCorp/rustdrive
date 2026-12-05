//! `CommentRepo`: comments and their mentions in `comments` and `comment_mentions` (design
//! D-3.5, migration 0504).
//!
//! Threads are one level deep and their keys are `NO ACTION`: a reply whose root is deleted
//! by a concurrent transaction fails its foreign key (409 `conflict`), and a root that still
//! has replies cannot be deleted (409 `conflict`). [`CommentRepo::reply_count`] locks the root
//! row, so between the count and the root's deletion no reply can join the thread: its foreign
//! key check waits for the lock.

use std::collections::HashMap;

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_application::ports::{CommentRepo, Thread};
use rustdrive_domain::{
    Anchor, Comment, CommentBody, CommentId, NodeId, Resolution, SubjectId, TenantId, Timestamp,
};
use serde_json::Value;
use uuid::Uuid;

use crate::error::db_err;
use crate::nodes::{parse_time_cursor, time_cursor};
use crate::tx::PgTx;

/// A `comments` row as selected below; its mentions are read separately.
struct Row {
    tenant_id: Uuid,
    id: Uuid,
    node_id: Uuid,
    thread_id: Uuid,
    parent_id: Option<Uuid>,
    author: String,
    body: Option<String>,
    anchor: Option<Value>,
    created_at: Timestamp,
    edited_at: Option<Timestamp>,
    deleted_at: Option<Timestamp>,
    resolved_by: Option<String>,
    resolved_at: Option<Timestamp>,
}

impl Row {
    fn into_comment(self, mentions: Vec<SubjectId>) -> Result<Comment, AppError> {
        let corrupt = |what: &str| AppError::internal(format!("comment {}: bad {what}", self.id));
        let body = self
            .body
            .map(CommentBody::parse)
            .transpose()
            .map_err(|_| corrupt("body"))?;
        let anchor = self
            .anchor
            .as_ref()
            .map(Anchor::parse)
            .transpose()
            .map_err(|_| corrupt("anchor"))?;
        let resolution = match (self.resolved_by, self.resolved_at) {
            (Some(by), Some(at)) => Some(Resolution {
                by: SubjectId::new(by),
                at,
            }),
            _ => None,
        };
        Ok(Comment {
            id: CommentId::from_uuid(self.id),
            tenant: TenantId::from_uuid(self.tenant_id),
            node: NodeId::from_uuid(self.node_id),
            thread: CommentId::from_uuid(self.thread_id),
            parent: self.parent_id.map(CommentId::from_uuid),
            author: SubjectId::new(self.author),
            body,
            anchor,
            mentions,
            created_at: self.created_at,
            edited_at: self.edited_at,
            deleted_at: self.deleted_at,
            resolution,
        })
    }
}

/// A foreign-key violation: the comment's root (or file) is gone.
fn is_missing_reference(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(db) if db.code().as_deref() == Some("23503"))
}

impl PgTx {
    /// The mentions of `ids`, each list sorted.
    async fn mentions_of(
        &mut self,
        tenant: TenantId,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, Vec<SubjectId>>, AppError> {
        let rows = sqlx::query!(
            r#"SELECT comment_id, subject_id FROM comment_mentions
               WHERE tenant_id = $1 AND comment_id = ANY($2)
               ORDER BY comment_id, subject_id"#,
            tenant.as_uuid(),
            ids,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let mut out: HashMap<Uuid, Vec<SubjectId>> = HashMap::new();
        for row in rows {
            out.entry(row.comment_id)
                .or_default()
                .push(SubjectId::new(row.subject_id));
        }
        Ok(out)
    }

    /// `rows` as comments, with their mentions (one query).
    async fn with_mentions(
        &mut self,
        tenant: TenantId,
        rows: Vec<Row>,
    ) -> Result<Vec<Comment>, AppError> {
        let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
        let mut mentions = self.mentions_of(tenant, &ids).await?;
        rows.into_iter()
            .map(|row| {
                let of_row = mentions.remove(&row.id).unwrap_or_default();
                row.into_comment(of_row)
            })
            .collect()
    }

    async fn one(
        &mut self,
        tenant: TenantId,
        row: Option<Row>,
    ) -> Result<Option<Comment>, AppError> {
        let Some(row) = row else { return Ok(None) };
        Ok(self.with_mentions(tenant, vec![row]).await?.pop())
    }

    /// Replaces the mentions of `comment`.
    async fn write_mentions(&mut self, comment: &Comment) -> Result<(), AppError> {
        let subjects: Vec<String> = comment
            .mentions
            .iter()
            .map(|m| m.as_str().to_owned())
            .collect();
        sqlx::query!(
            "DELETE FROM comment_mentions WHERE tenant_id = $1 AND comment_id = $2",
            comment.tenant.as_uuid(),
            comment.id.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        sqlx::query!(
            r#"INSERT INTO comment_mentions (tenant_id, comment_id, node_id, subject_id)
               SELECT $1, $2, $3, s FROM unnest($4::text[]) AS s"#,
            comment.tenant.as_uuid(),
            comment.id.as_uuid(),
            comment.node.as_uuid(),
            &subjects,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    /// The replies of the threads rooted at `roots`, oldest first.
    async fn replies_of(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        roots: &[Uuid],
    ) -> Result<Vec<Comment>, AppError> {
        let rows = sqlx::query_as!(
            Row,
            r#"SELECT tenant_id, id, node_id, thread_id, parent_id, author, body, anchor,
                      created_at, edited_at, deleted_at, resolved_by, resolved_at
               FROM comments
               WHERE tenant_id = $1 AND node_id = $2 AND thread_id = ANY($3)
                 AND parent_id IS NOT NULL
               ORDER BY created_at, id"#,
            tenant.as_uuid(),
            node.as_uuid(),
            roots,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        self.with_mentions(tenant, rows).await
    }
}

/// `roots` (one page) with their replies.
fn threads(roots: Vec<Comment>, replies: Vec<Comment>) -> Vec<Thread> {
    let mut by_thread: HashMap<CommentId, Vec<Comment>> = HashMap::new();
    for reply in replies {
        by_thread.entry(reply.thread).or_default().push(reply);
    }
    roots
        .into_iter()
        .map(|root| Thread {
            replies: by_thread.remove(&root.id).unwrap_or_default(),
            root,
        })
        .collect()
}

#[async_trait]
impl CommentRepo for PgTx {
    async fn insert(&mut self, comment: &Comment) -> Result<(), AppError> {
        sqlx::query!(
            r#"INSERT INTO comments (tenant_id, id, node_id, thread_id, parent_id, author, body,
                   anchor, created_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)"#,
            comment.tenant.as_uuid(),
            comment.id.as_uuid(),
            comment.node.as_uuid(),
            comment.thread.as_uuid(),
            comment.parent.map(|p| p.as_uuid()),
            comment.author.as_str(),
            comment.body.as_ref().map(CommentBody::as_str),
            comment.anchor.as_ref().map(Anchor::to_json),
            comment.created_at,
        )
        .execute(self.conn())
        .await
        .map_err(|e| {
            if is_missing_reference(&e) {
                AppError::conflict("the thread was deleted")
            } else {
                db_err(e)
            }
        })?;
        self.write_mentions(comment).await
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        id: CommentId,
    ) -> Result<Option<Comment>, AppError> {
        let row = sqlx::query_as!(
            Row,
            r#"SELECT tenant_id, id, node_id, thread_id, parent_id, author, body, anchor,
                      created_at, edited_at, deleted_at, resolved_by, resolved_at
               FROM comments WHERE tenant_id = $1 AND node_id = $2 AND id = $3"#,
            tenant.as_uuid(),
            node.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        self.one(tenant, row).await
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        id: CommentId,
    ) -> Result<Option<Comment>, AppError> {
        let row = sqlx::query_as!(
            Row,
            r#"SELECT tenant_id, id, node_id, thread_id, parent_id, author, body, anchor,
                      created_at, edited_at, deleted_at, resolved_by, resolved_at
               FROM comments WHERE tenant_id = $1 AND node_id = $2 AND id = $3
               FOR UPDATE"#,
            tenant.as_uuid(),
            node.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        self.one(tenant, row).await
    }

    async fn list_threads(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        resolved: Option<bool>,
        page: &PageRequest,
    ) -> Result<Page<Thread>, AppError> {
        let (at, after) = match &page.after {
            Some(cursor) => {
                let (at, id) = parse_time_cursor(cursor)?;
                (Some(at), Some(id))
            }
            None => (None, None),
        };
        let mut rows = sqlx::query_as!(
            Row,
            r#"SELECT tenant_id, id, node_id, thread_id, parent_id, author, body, anchor,
                      created_at, edited_at, deleted_at, resolved_by, resolved_at
               FROM comments
               WHERE tenant_id = $1 AND node_id = $2 AND parent_id IS NULL
                 AND ($3::bool IS NULL OR (resolved_at IS NOT NULL) = $3)
                 AND ($4::timestamptz IS NULL OR (created_at, id) < ($4, $5))
               ORDER BY created_at DESC, id DESC
               LIMIT $6"#,
            tenant.as_uuid(),
            node.as_uuid(),
            resolved,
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
            .map(|r| PageCursor(time_cursor(r.created_at, r.id)));
        let root_ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
        let roots = self.with_mentions(tenant, rows).await?;
        let replies = self.replies_of(tenant, node, &root_ids).await?;
        Ok(Page {
            items: threads(roots, replies),
            next,
        })
    }

    async fn update(&mut self, comment: &Comment) -> Result<bool, AppError> {
        let resolution = comment.resolution.as_ref();
        let done = sqlx::query!(
            r#"UPDATE comments
               SET body = $4, edited_at = $5, deleted_at = $6, resolved_by = $7,
                   resolved_at = $8
               WHERE tenant_id = $1 AND node_id = $2 AND id = $3"#,
            comment.tenant.as_uuid(),
            comment.node.as_uuid(),
            comment.id.as_uuid(),
            comment.body.as_ref().map(CommentBody::as_str),
            comment.edited_at,
            comment.deleted_at,
            resolution.map(|r| r.by.as_str()),
            resolution.map(|r| r.at),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        if done.rows_affected() == 0 {
            return Ok(false);
        }
        self.write_mentions(comment).await?;
        Ok(true)
    }

    async fn delete(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        id: CommentId,
    ) -> Result<bool, AppError> {
        let done = sqlx::query!(
            "DELETE FROM comments WHERE tenant_id = $1 AND node_id = $2 AND id = $3",
            tenant.as_uuid(),
            node.as_uuid(),
            id.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(|e| {
            if is_missing_reference(&e) {
                AppError::conflict("the thread still has replies")
            } else {
                db_err(e)
            }
        })?;
        Ok(done.rows_affected() > 0)
    }

    async fn reply_count(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        root: CommentId,
    ) -> Result<u32, AppError> {
        // Lock the root first, in a statement of its own: a reply's foreign-key check then
        // waits for this transaction, and the count below takes a snapshot after any reply
        // that held the lock up has committed.
        sqlx::query!(
            "SELECT id FROM comments WHERE tenant_id = $1 AND node_id = $2 AND id = $3 FOR UPDATE",
            tenant.as_uuid(),
            node.as_uuid(),
            root.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        let count = sqlx::query_scalar!(
            r#"SELECT count(*) AS "count!" FROM comments
               WHERE tenant_id = $1 AND node_id = $2 AND thread_id = $3
                 AND parent_id IS NOT NULL"#,
            tenant.as_uuid(),
            node.as_uuid(),
            root.as_uuid(),
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)?;
        u32::try_from(count).map_err(|_| AppError::internal("negative reply count"))
    }
}
