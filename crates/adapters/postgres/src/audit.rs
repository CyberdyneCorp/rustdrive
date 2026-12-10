//! `AuditLog`: the hash-chained audit tables (decision A3).
//!
//! The pool must connect as a member of `rustdrive_audit_writer` (`database.audit_url`) for
//! `pending_events`, `append` and `add_checkpoint`; the database refuses those inserts to
//! anyone else, refuses every update and delete, and checks that each entry links to its
//! predecessor (`migrations/0100_audit_roles.sql`). Pending events come from the
//! `audit_pending` queue a trigger fills (`migrations/0101_audit_pending.sql`), keyed by
//! `(tenant_id, event_seq)` because a moved tenant keeps its event numbers on another shard
//! (`migrations/1104_audit_pending_tenant.sql`). Events a move imported (`moved_in`) are never
//! queued: the source shard chained them before the move. The other reads work with the API
//! role too.
//!
//! The writer is a drain task (phase 8, T5, `residency.rs`): it chains the tenants `active` or
//! `fenced` on this shard, and its append passes the tenant gate with `allow_fenced`, so a
//! fenced tenant's chain is completed before its move copies it and a tenant this shard no
//! longer holds (or does not hold yet) is never written. It signs only `active` tenants'
//! heads, and its checkpoint passes the gate without `allow_fenced`: a checkpoint is not part
//! of the drain (nothing waits for it, and the drain could not count it, since it falls due by
//! time), so once a fenced tenant is drained the writer writes nothing more of it, and a move
//! copies or replicates exactly what it verifies (phase 9, `final_sync` after `draining`). The
//! head is signed on the tenant's shard once it is `active` again (after an unfence or an
//! abort, or on the destination after cut-over), well within the verification bounds'
//! `UNSIGNED_AGE_GRACE`.

use std::collections::BTreeSet;

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::AuditLog;
use rustdrive_application::ports::audit_log::{
    AuditEntry, ChainHead, Checkpoint, PendingEvent, UnsignedHead,
};
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_domain::{DriveId, EventSeq, NodeId, SubjectId, TenantId, Timestamp};
use serde_json::{Map, Value};
use sqlx::PgPool;
use uuid::Uuid;

use crate::error::db_err;
use crate::residency::gate_tenant;
use crate::{Database, ReplicaPool};

/// The audit tables over their own pool.
#[derive(Debug, Clone)]
pub struct PgAuditLog {
    pool: PgPool,
}

impl PgAuditLog {
    /// Uses `db`'s pool; connect it with the audit writer's credential to append.
    pub fn new(db: &Database) -> Self {
        Self {
            pool: db.pool().clone(),
        }
    }

    /// Reads over `replica`'s pool (phase 7, S14): for `audit.verify`'s chain reads. The
    /// sessions are read-only, so appends fail.
    pub fn on_replica(replica: &ReplicaPool) -> Self {
        Self {
            pool: replica.pool().clone(),
        }
    }

    /// The tenant whose organization ID, or tenant ID, is `org_or_id`.
    pub async fn resolve_tenant(&self, org_or_id: &str) -> Result<Option<TenantId>, AppError> {
        let id = sqlx::query_scalar!(
            "SELECT id FROM tenants WHERE org_id = $1 OR id::text = $1 LIMIT 1",
            org_or_id,
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(id.map(TenantId::from_uuid))
    }
}

struct EventRow {
    seq: i64,
    tenant_id: Uuid,
    drive_id: Option<Uuid>,
    node_id: Option<Uuid>,
    actor_id: Option<String>,
    kind: String,
    payload: Value,
    at: Timestamp,
}

/// Never fails: an event kind this build does not know is chained under its stored name, and
/// a payload that is not an object is kept under `"value"`, so one odd row cannot stall the
/// chain of every tenant.
impl From<EventRow> for PendingEvent {
    fn from(row: EventRow) -> Self {
        let payload = match row.payload {
            Value::Object(map) => map,
            other => Map::from_iter([("value".to_owned(), other)]),
        };
        PendingEvent {
            seq: EventSeq(row.seq),
            tenant: TenantId::from_uuid(row.tenant_id),
            drive: row.drive_id.map(DriveId::from_uuid),
            node: row.node_id.map(NodeId::from_uuid),
            actor: row.actor_id.map(SubjectId::new),
            kind: row.kind,
            payload,
            at: row.at,
        }
    }
}

struct EntryRow {
    tenant_id: Uuid,
    seq: i64,
    event_seq: i64,
    prev_hash: Vec<u8>,
    entry_hash: Vec<u8>,
    actor_id: Option<String>,
    action: String,
    target: Option<String>,
    payload: Value,
    at: Timestamp,
}

impl TryFrom<EntryRow> for AuditEntry {
    type Error = AppError;

    fn try_from(row: EntryRow) -> Result<Self, AppError> {
        Ok(AuditEntry {
            tenant: TenantId::from_uuid(row.tenant_id),
            seq: row.seq,
            event_seq: EventSeq(row.event_seq),
            prev_hash: row.prev_hash,
            entry_hash: row.entry_hash,
            actor: row.actor_id.map(SubjectId::new),
            action: row.action,
            target: row.target,
            payload: object(row.payload)?,
            at: row.at,
        })
    }
}

fn object(value: Value) -> Result<Map<String, Value>, AppError> {
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(AppError::internal("payload is not a JSON object")),
    }
}

/// A rejected append: a lost race with another writer, a gap or a broken link is a conflict.
#[allow(
    clippy::needless_pass_by_value,
    reason = "shaped for `map_err(append_err)`"
)]
fn append_err(err: sqlx::Error) -> AppError {
    let code = err
        .as_database_error()
        .and_then(sqlx::error::DatabaseError::code);
    // 23505: duplicate sequence or event; 23514: the link trigger refused the entry.
    let refused = matches!(code.as_deref(), Some("23505" | "23514"));
    if refused {
        AppError::conflict("the audit chain moved on; retry")
    } else {
        db_err(err)
    }
}

#[async_trait]
impl AuditLog for PgAuditLog {
    /// Visible queue rows are committed, so the event of a transaction still in flight is
    /// simply not returned yet. The queue holds only unchained events, so this costs
    /// O(pending) however long the history is.
    async fn pending_events(&self, limit: u16) -> Result<Vec<PendingEvent>, AppError> {
        let rows = sqlx::query_as!(
            EventRow,
            r#"SELECT e.seq, e.tenant_id, e.drive_id, e.node_id, e.actor_id, e.kind, e.payload,
                      e.at
               FROM audit_pending p
               JOIN events e ON e.tenant_id = p.tenant_id AND e.seq = p.event_seq
               WHERE p.tenant_id IN (SELECT tenant_id FROM tenant_residency
                                     WHERE state IN ('active', 'fenced'))
               ORDER BY p.event_seq, p.tenant_id
               LIMIT $1"#,
            i64::from(limit),
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(rows.into_iter().map(PendingEvent::from).collect())
    }

    async fn head(&self, tenant: TenantId) -> Result<Option<ChainHead>, AppError> {
        let row = sqlx::query!(
            "SELECT seq, entry_hash FROM audit_log WHERE tenant_id = $1
             ORDER BY seq DESC LIMIT 1",
            tenant.as_uuid(),
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(row.map(|r| ChainHead {
            seq: r.seq,
            hash: r.entry_hash,
        }))
    }

    async fn append(&self, entries: &[AuditEntry]) -> Result<(), AppError> {
        let mut tx = self.pool.begin().await.map_err(db_err)?;
        let gated: BTreeSet<TenantId> = entries.iter().map(|e| e.tenant).collect();
        for tenant in gated {
            gate_tenant(&mut tx, tenant, true).await?;
        }
        for e in entries {
            sqlx::query!(
                "INSERT INTO audit_log (tenant_id, seq, event_seq, prev_hash, entry_hash,
                                        actor_id, action, target, payload, at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
                e.tenant.as_uuid(),
                e.seq,
                e.event_seq.0,
                e.prev_hash,
                e.entry_hash,
                e.actor.as_ref().map(SubjectId::as_str),
                e.action,
                e.target,
                Value::Object(e.payload.clone()),
                e.at,
            )
            .execute(&mut *tx)
            .await
            .map_err(append_err)?;
        }
        let tenants: Vec<Uuid> = entries.iter().map(|e| e.tenant.as_uuid()).collect();
        let chained: Vec<i64> = entries.iter().map(|e| e.event_seq.0).collect();
        sqlx::query!(
            "DELETE FROM audit_pending
             WHERE (tenant_id, event_seq) IN (SELECT * FROM unnest($1::uuid[], $2::bigint[]))",
            &tenants,
            &chained,
        )
        .execute(&mut *tx)
        .await
        .map_err(db_err)?;
        tx.commit().await.map_err(append_err)
    }

    async fn entries(
        &self,
        tenant: TenantId,
        from: i64,
        page: &PageRequest,
    ) -> Result<Page<AuditEntry>, AppError> {
        let after = match &page.after {
            Some(cursor) => cursor
                .0
                .parse::<i64>()
                .map_err(|_| AppError::invalid("invalid page token"))?,
            None => 0,
        };
        let rows = sqlx::query_as!(
            EntryRow,
            "SELECT tenant_id, seq, event_seq, prev_hash, entry_hash, actor_id, action, target,
                    payload, at
             FROM audit_log
             WHERE tenant_id = $1 AND seq >= $2 AND seq > $3
             ORDER BY seq
             LIMIT $4",
            tenant.as_uuid(),
            from,
            after,
            i64::from(page.limit) + 1,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;
        let mut items = rows
            .into_iter()
            .map(AuditEntry::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        let next = if items.len() > page.limit_usize() {
            items.truncate(page.limit_usize());
            items.last().map(|e| PageCursor(e.seq.to_string()))
        } else {
            None
        };
        Ok(Page { items, next })
    }

    /// 409 `tenant_moving` when the tenant was fenced since its head was listed (see the
    /// module documentation).
    async fn add_checkpoint(&self, c: &Checkpoint) -> Result<(), AppError> {
        let mut tx = self.pool.begin().await.map_err(db_err)?;
        gate_tenant(&mut tx, c.tenant, false).await?;
        sqlx::query!(
            "INSERT INTO audit_checkpoints (tenant_id, seq, entry_hash, signature, kms_key_id, at)
             VALUES ($1, $2, $3, $4, $5, $6)",
            c.tenant.as_uuid(),
            c.seq,
            c.entry_hash,
            c.signature,
            c.kms_key_id,
            c.at,
        )
        .execute(&mut *tx)
        .await
        .map_err(append_err)?;
        tx.commit().await.map_err(append_err)
    }

    async fn unsigned_heads(&self) -> Result<Vec<UnsignedHead>, AppError> {
        let rows = sqlx::query!(
            // One index probe per tenant and table instead of scanning the whole log.
            r#"SELECT t.id AS "tenant_id!", head.seq AS "seq!", head.entry_hash AS "entry_hash!",
                      COALESCE(signed.seq, 0) AS "signed_seq!", oldest.at AS "oldest_at!"
               FROM tenants t
               CROSS JOIN LATERAL (
                   SELECT seq, entry_hash FROM audit_log a
                   WHERE a.tenant_id = t.id ORDER BY seq DESC LIMIT 1
               ) head
               LEFT JOIN LATERAL (
                   SELECT seq FROM audit_checkpoints c
                   WHERE c.tenant_id = t.id ORDER BY seq DESC LIMIT 1
               ) signed ON true
               JOIN audit_log oldest
                 ON oldest.tenant_id = t.id AND oldest.seq = COALESCE(signed.seq, 0) + 1
               WHERE head.seq > COALESCE(signed.seq, 0)
                 AND t.id IN (SELECT tenant_id FROM tenant_residency WHERE state = 'active')"#,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(rows
            .into_iter()
            .map(|r| UnsignedHead {
                tenant: TenantId::from_uuid(r.tenant_id),
                head: ChainHead {
                    seq: r.seq,
                    hash: r.entry_hash,
                },
                signed_seq: r.signed_seq,
                oldest_unsigned_at: r.oldest_at,
            })
            .collect())
    }

    async fn checkpoints(&self, tenant: TenantId, from: i64) -> Result<Vec<Checkpoint>, AppError> {
        let rows = sqlx::query!(
            "SELECT seq, entry_hash, signature, kms_key_id, at FROM audit_checkpoints
             WHERE tenant_id = $1 AND seq >= $2 ORDER BY seq",
            tenant.as_uuid(),
            from,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(rows
            .into_iter()
            .map(|r| Checkpoint {
                tenant,
                seq: r.seq,
                entry_hash: r.entry_hash,
                signature: r.signature,
                kms_key_id: r.kms_key_id,
                at: r.at,
            })
            .collect())
    }
}
