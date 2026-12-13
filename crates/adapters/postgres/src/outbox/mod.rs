//! `RelationshipOutbox` (`relationship_outbox`, design D-2.4).
//!
//! - A claim sets `lease_token` and `lease_until` in its own short transaction; finishing an
//!   entry matches the token, so a deliverer whose lease was taken over changes nothing.
//! - Commit order per object: an entry is claimable only while no older pending entry of its
//!   tenant shares an object with it (`objects && objects`).
//! - The relay reads a window of the oldest pending entries `FOR UPDATE`, picks the claimable
//!   ones in ID order in Rust (an entry behind an untaken older change to one of its objects
//!   waits, and so does one before its `retry_at`), and leases them. A row of the window that
//!   no longer decodes is marked `failed` rather than failing the pass.
//! - The overlap test runs on a GIN index of the pending entries' `objects` (migration 0350),
//!   so a large pending set (a backfill) does not slow down the request path's claims. The
//!   claim gathers the overlapping pending entries in a materialized CTE keyed on the entry's
//!   own `objects` only: with the ID or tenant range in the same scan, the planner prefers a
//!   B-tree walk over the whole backlog.
//! - Residency (phase 8, T5): the relay drains the tenants `active` or `fenced` on this shard
//!   (a fenced tenant's pending entries must reach the graph before its move copies it), and its
//!   lease passes the tenant gate with `allow_fenced`; the prune deletes only `active` tenants'
//!   entries, through the gate.
//!
//! Times are the database's (`now()`), never the application clock's.

mod payload;

use std::collections::BTreeSet;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::{
    Lease, LeaseToken, OutboxClaim, OutboxEntry, OutboxId, OutboxState, RelationshipOutbox,
};
use rustdrive_domain::{ObjectRef, RelationshipBatch, TenantId, Timestamp};
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;

/// Pending entries the relay reads per claimed entry, so a few blocked entries do not starve
/// the round.
const WINDOW_FACTOR: i64 = 10;
/// Most pending entries the relay reads at once.
const MAX_WINDOW: i64 = 1000;

struct Row {
    id: i64,
    tenant_id: Uuid,
    payload: serde_json::Value,
    state: String,
    attempts: i32,
    last_error: Option<String>,
    created_at: Timestamp,
    lease_token: Option<Uuid>,
    lease_until: Option<Timestamp>,
    retry_at: Option<Timestamp>,
}

impl Row {
    fn into_entry(self) -> Result<OutboxEntry, AppError> {
        let tenant = TenantId::from_uuid(self.tenant_id);
        let lease = match (self.lease_token, self.lease_until) {
            (Some(token), Some(until)) => Some(Lease {
                token: LeaseToken(token),
                until,
            }),
            _ => None,
        };
        Ok(OutboxEntry {
            id: OutboxId(self.id),
            tenant,
            batch: payload::decode(tenant, &self.payload)?,
            state: state(&self.state)?,
            attempts: u32::try_from(self.attempts).unwrap_or(0),
            last_error: self.last_error,
            created_at: self.created_at,
            lease,
            retry_at: self.retry_at,
        })
    }

    fn into_claim(self) -> Result<OutboxClaim, AppError> {
        let entry = self.into_entry()?;
        let token = entry
            .lease
            .map(|l| l.token)
            .ok_or_else(|| AppError::internal("a claimed outbox entry has no lease"))?;
        Ok(OutboxClaim { entry, token })
    }
}

fn state(text: &str) -> Result<OutboxState, AppError> {
    match text {
        "pending" => Ok(OutboxState::Pending),
        "delivered" => Ok(OutboxState::Delivered),
        "cancelled" => Ok(OutboxState::Cancelled),
        "failed" => Ok(OutboxState::Failed),
        other => Err(AppError::internal(format!("bad outbox state `{other}`"))),
    }
}

fn objects(batch: &RelationshipBatch) -> Vec<String> {
    batch
        .objects()
        .into_iter()
        .map(payload::object_text)
        .collect()
}

fn millis(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

/// Picks, in ID order, the entries the relay may take from the oldest pending ones (`window`,
/// ID order): at most `limit`, each free to take at `now` (`older_than` past its creation if
/// unleased, its lease expired otherwise) and not behind an older pending entry of its tenant
/// that changes a common object and is not taken.
fn pick(window: &[OutboxEntry], now: Timestamp, older_than: Duration, limit: usize) -> Vec<i64> {
    let mut blocked: BTreeSet<(TenantId, String)> = BTreeSet::new();
    let mut taken = Vec::new();
    for entry in window {
        let keys: Vec<(TenantId, String)> = objects(&entry.batch)
            .into_iter()
            .map(|o| (entry.tenant, o))
            .collect();
        let free = keys.iter().all(|k| !blocked.contains(k));
        let due = match entry.lease {
            Some(lease) => lease.until <= now,
            None => entry.created_at + older_than <= now && entry.retry_at.is_none_or(|t| t <= now),
        };
        if taken.len() < limit && free && due {
            taken.push(entry.id.0);
        } else {
            blocked.extend(keys);
        }
    }
    taken
}

impl PgTx {
    /// Ends a claim: `state` and the lease change only while the claim's token still holds.
    async fn finish(&mut self, claim: &OutboxClaim, state: OutboxState) -> Result<bool, AppError> {
        let done = sqlx::query!(
            r#"UPDATE relationship_outbox
               SET state = $3, lease_token = NULL, lease_until = NULL,
                   delivered_at = CASE WHEN $3 = 'delivered' THEN now() END
               WHERE id = $1 AND state = 'pending' AND lease_token = $2"#,
            claim.entry.id.0,
            claim.token.0,
            state.as_str(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() == 1)
    }

    /// The window's entries; a row that no longer decodes (a relation written by a newer
    /// version, a hand-edited payload) is marked failed so it cannot stall every pass.
    async fn decodable(&mut self, rows: Vec<Row>) -> Result<Vec<OutboxEntry>, AppError> {
        let mut entries = Vec::with_capacity(rows.len());
        for row in rows {
            let id = row.id;
            match row.into_entry() {
                Ok(entry) => entries.push(entry),
                Err(err) => self.fail_undecodable(id, &err.to_string()).await?,
            }
        }
        Ok(entries)
    }

    /// A drain task's write, through the tenant gate with `allow_fenced` (phase 8, T5).
    async fn fail_undecodable(&mut self, id: i64, error: &str) -> Result<(), AppError> {
        sqlx::query!(
            r#"UPDATE relationship_outbox
               SET state = 'failed', attempts = attempts + 1,
                   last_error = left('undecodable entry: ' || $2, 2000),
                   lease_token = NULL, lease_until = NULL
               WHERE id = $1 AND state = 'pending'
                 AND rustdrive_gate_tenant(tenant_id, true)"#,
            id,
            error,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }
}

#[async_trait]
impl RelationshipOutbox for PgTx {
    async fn enqueue(&mut self, batch: &RelationshipBatch) -> Result<OutboxId, AppError> {
        let id = sqlx::query_scalar!(
            r#"INSERT INTO relationship_outbox (tenant_id, payload, objects)
               VALUES ($1, $2, $3) RETURNING id"#,
            batch.tenant().as_uuid(),
            payload::encode(batch),
            &objects(batch),
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)?;
        Ok(OutboxId(id))
    }

    async fn get(
        &mut self,
        tenant: TenantId,
        id: OutboxId,
    ) -> Result<Option<OutboxEntry>, AppError> {
        let row = sqlx::query_as!(
            Row,
            r#"SELECT id, tenant_id, payload, state, attempts, last_error, created_at,
                      lease_token, lease_until, retry_at
               FROM relationship_outbox WHERE tenant_id = $1 AND id = $2"#,
            tenant.as_uuid(),
            id.0,
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(Row::into_entry).transpose()
    }

    async fn pending_for(
        &mut self,
        tenant: TenantId,
        object: ObjectRef,
    ) -> Result<Vec<OutboxId>, AppError> {
        let ids = sqlx::query_scalar!(
            r#"SELECT id FROM relationship_outbox
               WHERE tenant_id = $1 AND state = 'pending' AND objects && $2::text[]
               ORDER BY id"#,
            tenant.as_uuid(),
            &[payload::object_text(object)] as &[String],
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        Ok(ids.into_iter().map(OutboxId).collect())
    }

    async fn claim(
        &mut self,
        tenant: TenantId,
        id: OutboxId,
        lease_for: Duration,
    ) -> Result<Option<OutboxClaim>, AppError> {
        let row = sqlx::query_as!(
            Row,
            r#"WITH sharing AS MATERIALIZED (
                   SELECT p.id, p.tenant_id FROM relationship_outbox p
                   WHERE p.state = 'pending' AND p.objects && (
                       SELECT objects FROM relationship_outbox WHERE tenant_id = $1 AND id = $2))
               UPDATE relationship_outbox o
               SET lease_token = gen_random_uuid(),
                   lease_until = now() + $3::bigint * interval '1 millisecond'
               WHERE o.tenant_id = $1 AND o.id = $2 AND o.state = 'pending'
                 AND (o.lease_until IS NULL OR o.lease_until <= now())
                 AND NOT EXISTS (
                     SELECT 1 FROM sharing s WHERE s.tenant_id = o.tenant_id AND s.id < o.id)
               RETURNING id, tenant_id, payload, state, attempts, last_error, created_at,
                         lease_token, lease_until, retry_at"#,
            tenant.as_uuid(),
            id.0,
            millis(lease_for),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(Row::into_claim).transpose()
    }

    /// A drain task's read: tenants `active` or `fenced` on this shard, through the tenant gate
    /// with `allow_fenced` (phase 8, T5; see `residency.rs`).
    async fn claim_pending(
        &mut self,
        older_than: Duration,
        lease_for: Duration,
        limit: u32,
    ) -> Result<Vec<OutboxClaim>, AppError> {
        let window = (i64::from(limit) * WINDOW_FACTOR).min(MAX_WINDOW);
        let rows = sqlx::query_as!(
            Row,
            r#"SELECT id, tenant_id, payload, state, attempts, last_error, created_at,
                      lease_token, lease_until, retry_at
               FROM relationship_outbox
               WHERE state = 'pending'
                 AND tenant_id IN (SELECT tenant_id FROM tenant_residency
                                   WHERE state IN ('active', 'fenced'))
               ORDER BY id LIMIT $1 FOR UPDATE"#,
            window,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let pending = self.decodable(rows).await?;
        let now = sqlx::query_scalar!(r#"SELECT now() AS "now!""#)
            .fetch_one(self.conn())
            .await
            .map_err(db_err)?;
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let taken = pick(&pending, now, older_than, limit);
        let rows = sqlx::query_as!(
            Row,
            r#"UPDATE relationship_outbox
               SET lease_token = gen_random_uuid(),
                   lease_until = now() + $2::bigint * interval '1 millisecond'
               WHERE id = ANY($1) AND rustdrive_gate_tenant(tenant_id, true)
               RETURNING id, tenant_id, payload, state, attempts, last_error, created_at,
                         lease_token, lease_until, retry_at"#,
            &taken,
            millis(lease_for),
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let mut claims = rows
            .into_iter()
            .map(Row::into_claim)
            .collect::<Result<Vec<_>, _>>()?;
        claims.sort_by_key(|c| c.entry.id);
        Ok(claims)
    }

    async fn mark_delivered(&mut self, claim: &OutboxClaim) -> Result<bool, AppError> {
        self.finish(claim, OutboxState::Delivered).await
    }

    async fn cancel(&mut self, claim: &OutboxClaim) -> Result<bool, AppError> {
        self.finish(claim, OutboxState::Cancelled).await
    }

    async fn record_failure(
        &mut self,
        claim: &OutboxClaim,
        error: &str,
        retry_after: Duration,
    ) -> Result<bool, AppError> {
        let done = sqlx::query!(
            r#"UPDATE relationship_outbox
               SET attempts = attempts + 1, last_error = left($3, 2000),
                   lease_token = NULL, lease_until = NULL,
                   retry_at = now() + $4::bigint * interval '1 millisecond'
               WHERE id = $1 AND state = 'pending' AND lease_token = $2"#,
            claim.entry.id.0,
            claim.token.0,
            error,
            millis(retry_after),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() == 1)
    }

    async fn mark_failed(&mut self, claim: &OutboxClaim, error: &str) -> Result<bool, AppError> {
        let done = sqlx::query!(
            r#"UPDATE relationship_outbox
               SET state = 'failed', attempts = attempts + 1, last_error = left($3, 2000),
                   lease_token = NULL, lease_until = NULL
               WHERE id = $1 AND state = 'pending' AND lease_token = $2"#,
            claim.entry.id.0,
            claim.token.0,
            error,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() == 1)
    }

    async fn release(&mut self, claim: &OutboxClaim) -> Result<bool, AppError> {
        let done = sqlx::query!(
            r#"UPDATE relationship_outbox SET lease_token = NULL, lease_until = NULL
               WHERE id = $1 AND state = 'pending' AND lease_token = $2"#,
            claim.entry.id.0,
            claim.token.0,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected() == 1)
    }

    /// Only tenants `active` on this shard, through the tenant gate (phase 8, T5; see
    /// `residency.rs`).
    async fn prune(&mut self, older_than: Duration, limit: u32) -> Result<u64, AppError> {
        let done = sqlx::query!(
            r#"DELETE FROM relationship_outbox WHERE id IN (
                   SELECT p.id FROM (
                       SELECT id, tenant_id FROM relationship_outbox
                       WHERE state IN ('delivered', 'cancelled')
                         AND created_at < now() - $1::bigint * interval '1 millisecond'
                         AND tenant_id IN (SELECT tenant_id FROM tenant_residency
                                           WHERE state = 'active')
                       ORDER BY created_at LIMIT $2) p
                   WHERE rustdrive_gate_tenant(p.tenant_id, false))"#,
            millis(older_than),
            i64::from(limit),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(done.rows_affected())
    }
}
