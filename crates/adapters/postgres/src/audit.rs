//! `AuditLog`: the hash-chained audit tables (decision A3).
//!
//! The pool must connect as a member of `rustdrive_audit_writer` (`database.audit_url`) for
//! `append` and `add_checkpoint`; the database refuses those inserts to anyone else, refuses
//! every update and delete, and checks that each entry links to its predecessor
//! (`migrations/0100_audit_roles.sql`). Reads work with the API role too.

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::AuditLog;
use rustdrive_application::ports::audit_log::{AuditEntry, ChainHead, Checkpoint, UnsignedHead};
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_domain::{
    DriveId, Event, EventKind, EventSeq, NodeId, SubjectId, TenantId, Timestamp,
};
use serde_json::{Map, Value};
use sqlx::PgPool;
use uuid::Uuid;

use crate::Database;
use crate::error::db_err;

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

impl TryFrom<EventRow> for Event {
    type Error = AppError;

    fn try_from(row: EventRow) -> Result<Self, AppError> {
        let kind = EventKind::parse(&row.kind)
            .ok_or_else(|| AppError::internal(format!("unknown event kind {}", row.kind)))?;
        Ok(Event {
            seq: EventSeq(row.seq),
            at: row.at,
            tenant: TenantId::from_uuid(row.tenant_id),
            drive: row.drive_id.map(DriveId::from_uuid),
            node: row.node_id.map(NodeId::from_uuid),
            actor: row.actor_id.map(SubjectId::new),
            kind,
            payload: object(row.payload)?,
            audited: true,
        })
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
    async fn last_event_seq(&self) -> Result<Option<EventSeq>, AppError> {
        let seq = sqlx::query_scalar!("SELECT max(event_seq) FROM audit_log")
            .fetch_one(&self.pool)
            .await
            .map_err(db_err)?;
        Ok(seq.map(EventSeq))
    }

    /// Visible rows are committed, so an event of a transaction still in flight is simply not
    /// returned yet; the anti-join on `audit_log` picks it up once it commits.
    async fn pending_events(&self, after: EventSeq, limit: u16) -> Result<Vec<Event>, AppError> {
        let rows = sqlx::query_as!(
            EventRow,
            r#"SELECT e.seq, e.tenant_id, e.drive_id, e.node_id, e.actor_id, e.kind, e.payload,
                      e.at
               FROM events e
               WHERE e.audited AND e.seq > $1
                 AND NOT EXISTS (SELECT 1 FROM audit_log a WHERE a.event_seq = e.seq)
               ORDER BY e.seq
               LIMIT $2"#,
            after.0,
            i64::from(limit),
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;
        rows.into_iter().map(Event::try_from).collect()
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

    async fn add_checkpoint(&self, c: &Checkpoint) -> Result<(), AppError> {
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
        .execute(&self.pool)
        .await
        .map_err(append_err)?;
        Ok(())
    }

    async fn unsigned_heads(&self) -> Result<Vec<UnsignedHead>, AppError> {
        let rows = sqlx::query!(
            r#"WITH heads AS (
                   SELECT tenant_id, max(seq) AS seq FROM audit_log GROUP BY tenant_id
               ), signed AS (
                   SELECT tenant_id, max(seq) AS seq FROM audit_checkpoints GROUP BY tenant_id
               )
               SELECT h.tenant_id AS "tenant_id!", head.seq AS "seq!",
                      head.entry_hash AS "entry_hash!",
                      COALESCE(s.seq, 0) AS "signed_seq!", oldest.at AS "oldest_at!"
               FROM heads h
               LEFT JOIN signed s ON s.tenant_id = h.tenant_id
               JOIN audit_log head ON head.tenant_id = h.tenant_id AND head.seq = h.seq
               JOIN audit_log oldest
                 ON oldest.tenant_id = h.tenant_id AND oldest.seq = COALESCE(s.seq, 0) + 1
               WHERE h.seq > COALESCE(s.seq, 0)"#,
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
