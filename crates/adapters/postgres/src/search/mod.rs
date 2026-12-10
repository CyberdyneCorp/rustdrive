//! `SearchIndex` over `nodes` (design D-3.4, decision C8): one statement per batch of
//! candidates, with bound parameters only.
//!
//! ```text
//! SELECT <node columns> FROM nodes n
//! WHERE n.tenant_id = $tenant AND n.parent_id IS NOT NULL AND NOT n.quarantined
//!   [AND n.trashed_at IS NULL]                         -- unless the filter names `trashed`
//!   AND (n.drive_id = ANY($drives)                     -- the scope
//!        OR n.path <@ ARRAY(SELECT r.path FROM nodes r WHERE r.tenant_id = $tenant
//!                                                   AND r.id = ANY($roots)))
//!   AND (<filter>)                                     -- `filter.rs`
//!   [AND (<key>, n.id) > ($after_key, $after_id)]      -- `<` when descending
//! ORDER BY <key> <dir>, n.id <dir> LIMIT $limit
//! ```
//!
//! The port's guarantees map one to one onto the `WHERE` clause: tenant, scope, no drive root
//! (`parent_id IS NOT NULL`), no quarantined node (this port reads `nodes` itself, decision
//! C15), no trashed node unless asked, and the keyset after the cursor. Names sort in byte order
//! (`COLLATE "C"`), as in the fake.

mod filter;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use async_trait::async_trait;
use rustdrive_application::ports::{
    SearchCursor, SearchIndex, SearchOrder, SearchOrderKey, SearchScope, SortValue,
};
use rustdrive_application::{AppError, UnitOfWork};
use rustdrive_domain::{DriveId, FilterAst, Node, NodeId};
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;

use crate::Database;
use crate::error::db_err;
use crate::nodes::{COLUMNS, NodeRow, into_nodes};
use crate::reads::ReadSource;

/// Answers search candidates outside the use case's transactions.
#[derive(Debug, Clone)]
pub struct PgSearchIndex {
    source: ReadSource,
}

impl PgSearchIndex {
    /// Reads `db`'s pool directly.
    pub fn new(db: &Database) -> Self {
        Self {
            source: ReadSource::Pool(db.pool().clone()),
        }
    }

    /// Reads in read transactions of `uow`: over a tenant's unit of work, behind the tenant
    /// gate on the shard that holds the tenant (phase 8, T5).
    pub fn over(uow: Arc<dyn UnitOfWork>) -> Self {
        Self {
            source: ReadSource::Uow(uow),
        }
    }
}

#[async_trait]
impl SearchIndex for PgSearchIndex {
    async fn candidates(
        &self,
        scope: &SearchScope,
        filter: &FilterAst,
        order: SearchOrder,
        after: Option<&SearchCursor>,
        limit: usize,
    ) -> Result<Vec<Node>, AppError> {
        if scope.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let mut qb = QueryBuilder::new("");
        push_statement(&mut qb, scope, filter, order, after)?;
        qb.push(" LIMIT ")
            .push_bind(i64::try_from(limit).unwrap_or(i64::MAX));
        let mut conn = self.source.open().await?;
        let rows: Vec<NodeRow> = qb
            .build_query_as()
            .fetch_all(conn.conn()?)
            .await
            .map_err(db_err)?;
        conn.finish().await?;
        into_nodes(rows)
    }
}

/// Appends the statement without its `LIMIT`.
fn push_statement(
    qb: &mut QueryBuilder<Postgres>,
    scope: &SearchScope,
    filter: &FilterAst,
    order: SearchOrder,
    after: Option<&SearchCursor>,
) -> Result<(), AppError> {
    qb.push(format!("SELECT {COLUMNS} FROM nodes n"));
    qb.push(" WHERE n.tenant_id = ")
        .push_bind(scope.tenant.as_uuid())
        .push(" AND n.parent_id IS NOT NULL AND NOT n.quarantined");
    if !filter.includes_trashed() {
        qb.push(" AND n.trashed_at IS NULL");
    }
    push_scope(qb, scope);
    qb.push(" AND ");
    filter::push_expr(qb, filter.root(), &scope.caller)?;
    let keyset = Keyset(order);
    if let Some(cursor) = after {
        keyset.push_after(qb, cursor)?;
    }
    keyset.push_order_by(qb);
    Ok(())
}

/// `AND (n.drive_id = ANY(...) OR n.path <@ ARRAY(...))`, leaving out an empty half.
fn push_scope(qb: &mut QueryBuilder<Postgres>, scope: &SearchScope) {
    let drives: Vec<Uuid> = scope.drives.iter().map(DriveId::as_uuid).collect();
    let roots: Vec<Uuid> = scope.roots.iter().map(NodeId::as_uuid).collect();
    qb.push(" AND (");
    if !drives.is_empty() {
        qb.push("n.drive_id = ANY(").push_bind(drives).push(")");
        if !roots.is_empty() {
            qb.push(" OR ");
        }
    }
    if !roots.is_empty() {
        qb.push("n.path <@ ARRAY(SELECT r.path FROM nodes r WHERE r.tenant_id = ")
            .push_bind(scope.tenant.as_uuid())
            .push(" AND r.id = ANY(")
            .push_bind(roots)
            .push("))");
    }
    qb.push(")");
}

/// The order of a search and the keyset condition that continues it.
struct Keyset(SearchOrder);

impl Keyset {
    fn key_sql(&self) -> &'static str {
        match self.0.key {
            SearchOrderKey::Name => "n.name COLLATE \"C\"",
            SearchOrderKey::Modified => "n.updated_at",
            SearchOrderKey::Created => "n.created_at",
            SearchOrderKey::Size => "n.size",
        }
    }

    fn direction(&self) -> &'static str {
        if self.0.descending { "DESC" } else { "ASC" }
    }

    /// `AND (<key>, n.id) > ($value, $id)`, `<` when descending.
    fn push_after(
        &self,
        qb: &mut QueryBuilder<Postgres>,
        cursor: &SearchCursor,
    ) -> Result<(), AppError> {
        let op = if self.0.descending { "<" } else { ">" };
        qb.push(format!(" AND ({}, n.id) {op} (", self.key_sql()));
        match (self.0.key, &cursor.value) {
            (SearchOrderKey::Name, SortValue::Name(name)) => {
                qb.push_bind(name.clone()).push(" COLLATE \"C\"")
            }
            (SearchOrderKey::Modified | SearchOrderKey::Created, SortValue::Time(at)) => {
                qb.push_bind(*at)
            }
            (SearchOrderKey::Size, SortValue::Size(size)) => {
                qb.push_bind(i64::try_from(*size).unwrap_or(i64::MAX))
            }
            _ => return Err(AppError::invalid("the page token is invalid")),
        };
        qb.push(", ").push_bind(cursor.id.as_uuid()).push(")");
        Ok(())
    }

    fn push_order_by(&self, qb: &mut QueryBuilder<Postgres>) {
        let dir = self.direction();
        qb.push(format!(" ORDER BY {} {dir}, n.id {dir}", self.key_sql()));
    }
}
