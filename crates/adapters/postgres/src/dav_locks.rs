//! `DavLockRepo`: WebDAV locks in `dav_locks` (migration 0703, decision C14 of D-4a.6),
//! shared by every node. Expired rows are filtered out when read and deleted by the
//! `dav.lock_sweep` singleton.
//!
//! A node's covering locks come from the labels of its ltree `path` (its ancestors' IDs, the
//! node last), each probed through `dav_locks_by_node`. The locks inside a subtree are found
//! from the tenant's live locks, joined to their nodes' paths: there are few locks, and a
//! subtree can be huge.
//!
//! Inserts serialize per drive through a transaction-scoped advisory lock (see `insert`
//! below), not through row locks on the tree: a chain of `FOR UPDATE` row locks could
//! deadlock with tree writes that lock rows in another order.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::DavLockRepo;
use rustdrive_domain::{
    DavLock, LockDepth, LockScope, LockToken, NodeId, SubjectId, TenantId, Timestamp,
};
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;

struct LockRow {
    tenant_id: Uuid,
    token: String,
    node_id: Uuid,
    owner_id: String,
    owner_info: Option<String>,
    scope: String,
    depth: String,
    expires_at: Timestamp,
}

impl LockRow {
    fn into_lock(self) -> Result<DavLock, AppError> {
        let stored = |what: &str| AppError::internal(format!("a stored lock has a bad {what}"));
        Ok(DavLock {
            tenant: TenantId::from_uuid(self.tenant_id),
            token: LockToken::parse(&self.token).map_err(|_| stored("token"))?,
            node: NodeId::from_uuid(self.node_id),
            owner: SubjectId::new(self.owner_id),
            owner_info: self.owner_info,
            scope: LockScope::parse(&self.scope).ok_or_else(|| stored("scope"))?,
            depth: LockDepth::parse(&self.depth).ok_or_else(|| stored("depth"))?,
            expires_at: self.expires_at,
        })
    }
}

fn locks(rows: Vec<LockRow>) -> Result<Vec<DavLock>, AppError> {
    rows.into_iter().map(LockRow::into_lock).collect()
}

/// A duplicate token is 409 (tokens are random, so only a replayed insert hits it); a node
/// gone meanwhile is 404.
fn insert_err(err: sqlx::Error) -> AppError {
    match &err {
        sqlx::Error::Database(db) if db.is_unique_violation() => {
            AppError::conflict("the lock token exists")
        }
        sqlx::Error::Database(db) if db.is_foreign_key_violation() => AppError::not_found(),
        _ => db_err(err),
    }
}

#[async_trait]
impl DavLockRepo for PgTx {
    /// Takes the drive's transaction-scoped advisory lock first, so LOCKs in one drive (each
    /// inserting, then checking for conflicts in the same transaction) decide one after the
    /// other without locking any tree row. A node that does not exist takes no lock and fails
    /// the insert as 404.
    async fn insert(&mut self, lock: &DavLock) -> Result<(), AppError> {
        sqlx::query!(
            r#"SELECT pg_advisory_xact_lock(
                      hashtextextended('dav_locks:' || drive_id::text, 0))::text IS NOT NULL
                   AS "locked!"
               FROM nodes WHERE tenant_id = $1 AND id = $2"#,
            lock.tenant.as_uuid(),
            lock.node.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        sqlx::query!(
            r#"INSERT INTO dav_locks
                   (tenant_id, token, node_id, owner_id, owner_info, scope, depth, expires_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"#,
            lock.tenant.as_uuid(),
            lock.token.as_str(),
            lock.node.as_uuid(),
            lock.owner.as_str(),
            lock.owner_info.as_deref(),
            lock.scope.as_str(),
            lock.depth.as_str(),
            lock.expires_at,
        )
        .execute(self.conn())
        .await
        .map_err(insert_err)?;
        Ok(())
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        token: &LockToken,
    ) -> Result<Option<DavLock>, AppError> {
        let row = sqlx::query_as!(
            LockRow,
            r#"SELECT tenant_id, token, node_id, owner_id, owner_info, scope, depth, expires_at
               FROM dav_locks WHERE tenant_id = $1 AND token = $2"#,
            tenant.as_uuid(),
            token.as_str(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(LockRow::into_lock).transpose()
    }

    async fn covering(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        at: Timestamp,
    ) -> Result<Vec<DavLock>, AppError> {
        let rows = sqlx::query_as!(
            LockRow,
            r#"SELECT l.tenant_id, l.token, l.node_id, l.owner_id, l.owner_info, l.scope,
                      l.depth, l.expires_at
               FROM nodes n
               CROSS JOIN LATERAL unnest(string_to_array(n.path::text, '.')) AS a(label)
               JOIN dav_locks l ON l.tenant_id = n.tenant_id AND l.node_id = a.label::uuid
               WHERE n.tenant_id = $1 AND n.id = $2 AND l.expires_at > $3
                 AND (l.node_id = n.id OR l.depth = 'infinity')
               ORDER BY l.created_at, l.token"#,
            tenant.as_uuid(),
            node.as_uuid(),
            at,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        locks(rows)
    }

    async fn inside(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        at: Timestamp,
    ) -> Result<Vec<DavLock>, AppError> {
        let rows = sqlx::query_as!(
            LockRow,
            r#"SELECT l.tenant_id, l.token, l.node_id, l.owner_id, l.owner_info, l.scope,
                      l.depth, l.expires_at
               FROM nodes r
               JOIN dav_locks l ON l.tenant_id = r.tenant_id AND l.expires_at > $3
                               AND l.node_id <> r.id
               JOIN nodes ln ON ln.tenant_id = l.tenant_id AND ln.id = l.node_id
                            AND ln.path <@ r.path
               WHERE r.tenant_id = $1 AND r.id = $2
               ORDER BY l.created_at, l.token"#,
            tenant.as_uuid(),
            node.as_uuid(),
            at,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        locks(rows)
    }

    async fn refresh(
        &mut self,
        tenant: TenantId,
        token: &LockToken,
        expires_at: Timestamp,
    ) -> Result<bool, AppError> {
        let done = sqlx::query!(
            "UPDATE dav_locks SET expires_at = $3 WHERE tenant_id = $1 AND token = $2",
            tenant.as_uuid(),
            token.as_str(),
            expires_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() > 0)
    }

    async fn delete(&mut self, tenant: TenantId, token: &LockToken) -> Result<bool, AppError> {
        let done = sqlx::query!(
            "DELETE FROM dav_locks WHERE tenant_id = $1 AND token = $2",
            tenant.as_uuid(),
            token.as_str(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() > 0)
    }

    /// Only tenants `active` on this shard, through the tenant gate (phase 8, T5; see
    /// `residency.rs`).
    async fn delete_expired(&mut self, before: Timestamp, limit: u32) -> Result<u64, AppError> {
        let done = sqlx::query!(
            r#"DELETE FROM dav_locks
               WHERE (tenant_id, token) IN (
                   SELECT p.tenant_id, p.token FROM (
                       SELECT tenant_id, token FROM dav_locks
                       WHERE expires_at < $1
                         AND tenant_id IN (SELECT tenant_id FROM tenant_residency
                                           WHERE state = 'active')
                       ORDER BY expires_at
                       LIMIT $2
                       FOR UPDATE SKIP LOCKED) p
                   WHERE rustdrive_gate_tenant(p.tenant_id, false))"#,
            before,
            i64::from(limit),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected())
    }
}
