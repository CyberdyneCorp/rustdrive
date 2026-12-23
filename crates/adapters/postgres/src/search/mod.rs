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
//! A filter that needs `name ~ "..."` with a part the trigram index can look up first lists the
//! tenant's nodes with such a name, up to [`NAME_LIST_CAP`] (`$cap`):
//!
//! ```text
//! WITH named AS MATERIALIZED (SELECT n.id FROM nodes n WHERE <tenant, no root, ...>
//!                             AND n.name ILIKE $part LIMIT $cap + 1)
//! (<the statement above> AND (SELECT count(*) FROM named) <= $cap AND n.id IN named)
//! UNION ALL
//! (<the statement above> AND (SELECT count(*) FROM named) > $cap)
//! ```
//!
//! Only one half runs: the listed nodes are sorted, or, when the name is a common one, the
//! order's index is walked until the page is full. Left to choose alone, PostgreSQL guesses that
//! matches are spread evenly over time, and walked 870,000 of 1,000,000 nodes for a name that
//! only old files have. Such a statement is not kept prepared, so that a small tenant's list is
//! planned for that tenant and not for an average one.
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
    name_list_cap: i64,
}

/// The most nodes a search by name lists before it walks the order's index instead. Listing and
/// sorting this many takes tens of milliseconds; a name that more nodes have fills a page soon.
const NAME_LIST_CAP: i64 = 20_000;

impl PgSearchIndex {
    /// Reads `db`'s pool directly.
    pub fn new(db: &Database) -> Self {
        Self {
            source: ReadSource::Pool(db.pool().clone()),
            name_list_cap: NAME_LIST_CAP,
        }
    }

    /// Reads in read transactions of `uow`: over a tenant's unit of work, behind the tenant
    /// gate on the shard that holds the tenant (phase 8, T5).
    pub fn over(uow: Arc<dyn UnitOfWork>) -> Self {
        Self {
            source: ReadSource::Uow(uow),
            name_list_cap: NAME_LIST_CAP,
        }
    }

    /// Lists at most `cap` nodes by name, for tests of the walk on a small tenant.
    #[must_use]
    pub fn with_name_list_cap(mut self, cap: i64) -> Self {
        self.name_list_cap = cap;
        self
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
        let page = Page {
            scope,
            filter,
            order,
            after,
            limit: i64::try_from(limit).unwrap_or(i64::MAX),
        };
        let mut qb = QueryBuilder::new("");
        let by_name = page.push(&mut qb, self.name_list_cap)?;
        let mut conn = self.source.open().await?;
        let rows: Vec<NodeRow> = qb
            .build_query_as()
            .persistent(!by_name)
            .fetch_all(conn.conn()?)
            .await
            .map_err(db_err)?;
        conn.finish().await?;
        into_nodes(rows)
    }
}

/// One batch of candidates to find.
struct Page<'a> {
    scope: &'a SearchScope,
    filter: &'a FilterAst,
    order: SearchOrder,
    after: Option<&'a SearchCursor>,
    limit: i64,
}

impl Page<'_> {
    /// Appends the whole statement; whether it lists nodes by name first.
    fn push(&self, qb: &mut QueryBuilder<Postgres>, cap: i64) -> Result<bool, AppError> {
        let Some(part) = filter::listable_name(self.filter.root()) else {
            self.push_select(qb, |_| {})?;
            return Ok(false);
        };
        qb.push("WITH named AS MATERIALIZED (SELECT n.id FROM nodes n");
        self.push_searchable(qb);
        qb.push(" AND n.name ILIKE ")
            .push_bind(filter::like_pattern(part))
            .push(" LIMIT ")
            .push_bind(cap.saturating_add(1))
            .push(") (");
        self.push_select(qb, |qb| {
            qb.push(" AND (SELECT count(*) FROM named) <= ")
                .push_bind(cap)
                .push(" AND n.id = ANY(ARRAY(SELECT id FROM named))");
        })?;
        qb.push(") UNION ALL (");
        self.push_select(qb, |qb| {
            qb.push(" AND (SELECT count(*) FROM named) > ")
                .push_bind(cap);
        })?;
        qb.push(")");
        Ok(true)
    }

    /// The nodes of the page that also meet the condition `only` appends.
    fn push_select(
        &self,
        qb: &mut QueryBuilder<Postgres>,
        only: impl FnOnce(&mut QueryBuilder<Postgres>),
    ) -> Result<(), AppError> {
        qb.push(format!("SELECT {COLUMNS} FROM nodes n"));
        self.push_searchable(qb);
        push_scope(qb, self.scope);
        only(qb);
        qb.push(" AND ");
        filter::push_expr(qb, self.filter.root(), &self.scope.caller)?;
        let keyset = Keyset(self.order);
        if let Some(cursor) = self.after {
            keyset.push_after(qb, cursor)?;
        }
        keyset.push_order_by(qb);
        qb.push(" LIMIT ").push_bind(self.limit);
        Ok(())
    }

    /// The nodes any search of the tenant may see.
    fn push_searchable(&self, qb: &mut QueryBuilder<Postgres>) {
        qb.push(" WHERE n.tenant_id = ")
            .push_bind(self.scope.tenant.as_uuid())
            .push(" AND n.parent_id IS NOT NULL AND NOT n.quarantined");
        if !self.filter.includes_trashed() {
            qb.push(" AND n.trashed_at IS NULL");
        }
    }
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
