//! `EventReader`: the change feed's view of the event log (tasks 9.3, 9.4).
//!
//! **Safe watermark.** `events.seq` is drawn at insert, but transactions commit in another
//! order. Every event writer holds a shared advisory lock in [`WRITER_NAMESPACE`] from just
//! before it draws its number until it ends (`migrations/0250_events_feed.sql`). The watermark
//! is the last number drawn, taken *before* listing the transactions that hold the lock; once
//! all of those have ended, every number up to it is committed or rolled back. Writers that
//! start later draw higher numbers, and transactions that write no events are never waited for.
//! Callers read in the same READ COMMITTED transaction afterwards, so the read's snapshot sees
//! every committed event up to the watermark.
//!
//! **Moved tenants.** A sequence number is unique per tenant, not per database: a tenant moved
//! from another shard keeps its numbers (`events` is keyed by `(tenant_id, seq)`, migrations
//! 1100-1104). Its imported rows carry `moved_in`; [`EventReader::read`] returns them (the
//! change feed spans the move), while [`EventReader::tenants_with_kinds`] skips them, because
//! the source shard's consumers already acted on them.

use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::EventReader;
use rustdrive_application::ports::event_reader::EventQuery;
use rustdrive_domain::{
    DriveId, Event, EventKind, EventSeq, FeedVisibility, NodeId, SubjectId, TenantId, Timestamp,
};
use serde_json::Value;
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;

/// The advisory-lock namespace event writers hold (the first key of the two-key form; see
/// `singleton.rs` for the others). Must match `events_next_seq()` in migration 0250.
const WRITER_NAMESPACE: i32 = 0x5244_0003;

/// How long [`EventReader::safe_watermark`] waits for in-flight writers before answering
/// `unavailable`. Writer transactions last milliseconds; this only trips on a stuck one.
const MAX_WAIT: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(5);
/// A wait this long is logged once with the writers' virtual transaction IDs, so the
/// transaction holding up the feed can be found in `pg_stat_activity`/`pg_locks`.
const WARN_AFTER: Duration = Duration::from_millis(500);

/// An `events` row as selected.
struct EventRow {
    seq: i64,
    at: Timestamp,
    tenant_id: Uuid,
    drive_id: Option<Uuid>,
    node_id: Option<Uuid>,
    actor_id: Option<String>,
    kind: String,
    payload: Value,
    audited: bool,
}

impl EventRow {
    fn into_event(self) -> Result<Event, AppError> {
        let kind = EventKind::parse(&self.kind)
            .ok_or_else(|| AppError::internal(format!("unknown event kind {}", self.kind)))?;
        let Value::Object(payload) = self.payload else {
            return Err(AppError::internal("event payload is not an object"));
        };
        Ok(Event {
            seq: EventSeq(self.seq),
            at: self.at,
            tenant: TenantId::from_uuid(self.tenant_id),
            drive: self.drive_id.map(DriveId::from_uuid),
            node: self.node_id.map(NodeId::from_uuid),
            actor: self.actor_id.map(SubjectId::new),
            kind,
            payload,
            audited: self.audited,
        })
    }
}

/// Wire names of the kinds with `visibility`.
fn kinds_with(visibility: FeedVisibility) -> Vec<String> {
    EventKind::ALL
        .iter()
        .filter(|k| k.feed_visibility() == visibility)
        .map(|k| k.as_str().to_owned())
        .collect()
}

impl PgTx {
    /// The last sequence number any transaction has drawn, committed or not.
    async fn last_drawn(&mut self) -> Result<i64, AppError> {
        sqlx::query_scalar!(
            r#"SELECT COALESCE(pg_sequence_last_value('events_seq_seq'), 0) AS "last!""#
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)
    }

    /// Transactions of this database now holding the writer lock, limited to `among` if given.
    async fn writers(&mut self, among: Option<&[String]>) -> Result<Vec<String>, AppError> {
        let writers = sqlx::query_scalar!(
            r#"SELECT virtualtransaction AS "vxid!" FROM pg_locks
               WHERE locktype = 'advisory' AND granted
                 AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
                 AND classid = $1::int::oid AND objid = 0 AND objsubid = 2
                 AND ($2::text[] IS NULL OR virtualtransaction = ANY($2))"#,
            WRITER_NAMESPACE,
            among as Option<&[String]>,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(writers)
    }
}

#[async_trait]
impl EventReader for PgTx {
    async fn safe_watermark(&mut self) -> Result<EventSeq, AppError> {
        self.safe_watermark_within(MAX_WAIT).await
    }

    async fn safe_watermark_within(&mut self, max_wait: Duration) -> Result<EventSeq, AppError> {
        // Order matters: the number first, then the writers that may still hold lower ones.
        let last = self.last_drawn().await?;
        let mut writers = self.writers(None).await?;
        let started = tokio::time::Instant::now();
        let mut warned = false;
        while !writers.is_empty() {
            let waited = started.elapsed();
            if waited >= WARN_AFTER && !warned {
                tracing::warn!(
                    ?writers,
                    ?waited,
                    "change feed waiting on open event writers"
                );
                warned = true;
            }
            if waited >= max_wait {
                return Err(
                    AppError::unavailable("the change feed is busy; retry shortly")
                        .with_retry_after(Duration::from_secs(1)),
                );
            }
            tokio::time::sleep(POLL).await;
            writers = self.writers(Some(&writers)).await?;
        }
        Ok(EventSeq(last))
    }

    async fn read(&mut self, query: &EventQuery) -> Result<Vec<Event>, AppError> {
        let drives: Option<Vec<Uuid>> = query
            .drives
            .as_ref()
            .map(|ds| ds.iter().map(DriveId::as_uuid).collect());
        let caller = query.visible_to.as_ref().map(SubjectId::as_str);
        // Quota events belong to no drive: they pass the drive filter only through `quota`.
        let quota_kinds = match query.quota {
            Some(_) => kinds_with(FeedVisibility::Quota),
            None => Vec::new(),
        };
        let quota_admin = query.quota.is_some_and(|q| q.admin);
        let rows = sqlx::query_as!(
            EventRow,
            r#"SELECT seq, at, tenant_id, drive_id, node_id, actor_id, kind, payload, audited
               FROM events
               WHERE tenant_id = $1 AND seq > $2 AND seq <= $3
                 AND ((($4::uuid[] IS NULL OR drive_id = ANY($4))
                       AND ($5::text IS NULL OR kind = ANY($6)
                            OR (kind = ANY($7) AND actor_id = $5)))
                      OR (drive_id IS NULL AND kind = ANY($9)
                          AND ($10 OR payload->>'subject' = $5)))
               ORDER BY seq
               LIMIT $8"#,
            query.tenant.as_uuid(),
            query.after.0,
            query.up_to.0,
            drives.as_deref() as Option<&[Uuid]>,
            caller,
            &kinds_with(FeedVisibility::Readers),
            &kinds_with(FeedVisibility::Actor),
            i64::from(query.limit),
            &quota_kinds,
            quota_admin,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        rows.into_iter().map(EventRow::into_event).collect()
    }

    /// A plain read, with no residency filter and no gate: the decision-cache invalidator and
    /// the revocation follower must see a tenant that moved away after its change was written
    /// (phase 8, T5). The webhook dispatcher gates each tenant it writes for itself.
    async fn tenants_with_kinds(
        &mut self,
        after: EventSeq,
        up_to: EventSeq,
        kinds: &[EventKind],
    ) -> Result<Vec<TenantId>, AppError> {
        let kinds: Vec<&str> = kinds.iter().map(|k| k.as_str()).collect();
        let tenants = sqlx::query_scalar!(
            "SELECT DISTINCT tenant_id FROM events
             WHERE seq > $1 AND seq <= $2 AND kind = ANY($3) AND NOT moved_in",
            after.0,
            up_to.0,
            &kinds as &[&str],
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(tenants.into_iter().map(TenantId::from_uuid).collect())
    }

    /// Reads by `events_by_time`: `since` is seconds ago, so the range is short.
    async fn recent_for_node(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        kinds: &[EventKind],
        since: Timestamp,
    ) -> Result<Vec<Event>, AppError> {
        let kinds: Vec<&str> = kinds.iter().map(|k| k.as_str()).collect();
        let rows = sqlx::query_as!(
            EventRow,
            r#"SELECT seq, at, tenant_id, drive_id, node_id, actor_id, kind, payload, audited
               FROM events
               WHERE at >= $1 AND tenant_id = $2 AND node_id = $3 AND kind = ANY($4)
               ORDER BY seq"#,
            since,
            tenant.as_uuid(),
            node.as_uuid(),
            &kinds as &[&str],
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        rows.into_iter().map(EventRow::into_event).collect()
    }

    async fn oldest(&mut self, tenant: TenantId) -> Result<Option<EventSeq>, AppError> {
        let seq = sqlx::query_scalar!(
            "SELECT min(seq) FROM events WHERE tenant_id = $1",
            tenant.as_uuid(),
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)?;
        Ok(seq.map(EventSeq))
    }

    /// Audited events stay until the audit writer has chained them.
    async fn purge_before(&mut self, before: Timestamp, limit: u32) -> Result<u64, AppError> {
        let done = sqlx::query!(
            r#"DELETE FROM events WHERE (tenant_id, seq) IN (
                   SELECT p.tenant_id, p.seq FROM (
                       SELECT e.tenant_id, e.seq FROM events e
                       WHERE e.at < $1
                         AND e.tenant_id IN (SELECT tenant_id FROM tenant_residency
                                             WHERE state = 'active')
                         AND (NOT e.audited
                              OR EXISTS (SELECT 1 FROM audit_log a
                                         WHERE a.tenant_id = e.tenant_id
                                           AND a.event_seq = e.seq))
                       ORDER BY e.at
                       LIMIT $2) p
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
