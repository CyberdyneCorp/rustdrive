//! `WebhookDeliveryRepo`: deliveries, their attempts and the dispatcher's position
//! (`webhook_deliveries`, `webhook_attempts`, `webhook_dispatch_state`, migration 0800; phase 5
//! decisions C9 to C11 and C20).

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::WebhookDeliveryRepo;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_application::ports::webhook_delivery_repo::DeliveryLogEntry;
use rustdrive_domain::{
    AttemptStatus, DeliveryId, DeliveryState, EventKind, EventSeq, NodeId, TenantId, Timestamp,
    WebhookAttempt, WebhookDelivery, WebhookId,
};
use uuid::Uuid;

use crate::error::db_err;
use crate::tx::PgTx;

/// A `webhook_deliveries` row as selected below.
struct DeliveryRow {
    tenant_id: Uuid,
    id: Uuid,
    subscription_id: Uuid,
    event_seq: i64,
    event_kind: String,
    node_id: Option<Uuid>,
    generation: i32,
    webhook_id: String,
    state: String,
    attempts: i32,
    next_attempt_at: Option<Timestamp>,
    created_at: Timestamp,
}

impl DeliveryRow {
    fn into_delivery(self) -> Result<WebhookDelivery, AppError> {
        Ok(WebhookDelivery {
            id: DeliveryId::from_uuid(self.id),
            tenant: TenantId::from_uuid(self.tenant_id),
            subscription: WebhookId::from_uuid(self.subscription_id),
            event_seq: EventSeq(self.event_seq),
            event_kind: EventKind::parse(&self.event_kind).ok_or_else(|| corrupt("event kind"))?,
            node: self.node_id.map(NodeId::from_uuid),
            generation: u32::try_from(self.generation).map_err(|_| corrupt("generation"))?,
            webhook_id: self.webhook_id,
            state: DeliveryState::parse(&self.state).ok_or_else(|| corrupt("state"))?,
            attempts: u32::try_from(self.attempts).map_err(|_| corrupt("attempts"))?,
            next_attempt_at: self.next_attempt_at,
            created_at: self.created_at,
        })
    }
}

/// One line of the delivery log: a delivery joined with one of its attempts.
struct LogRow {
    tenant_id: Uuid,
    id: Uuid,
    subscription_id: Uuid,
    event_seq: i64,
    event_kind: String,
    node_id: Option<Uuid>,
    generation: i32,
    webhook_id: String,
    state: String,
    attempts: i32,
    next_attempt_at: Option<Timestamp>,
    created_at: Timestamp,
    attempt: i32,
    attempted_at: Timestamp,
    attempt_status: String,
    response_code: Option<i32>,
    error_class: Option<String>,
}

impl LogRow {
    fn into_entry(self) -> Result<DeliveryLogEntry, AppError> {
        let attempt = WebhookAttempt {
            tenant: TenantId::from_uuid(self.tenant_id),
            delivery: DeliveryId::from_uuid(self.id),
            number: u32::try_from(self.attempt).map_err(|_| corrupt("attempt"))?,
            at: self.attempted_at,
            status: AttemptStatus::parse(&self.attempt_status)
                .ok_or_else(|| corrupt("attempt status"))?,
            response_code: self
                .response_code
                .map(|c| u16::try_from(c).map_err(|_| corrupt("response code")))
                .transpose()?,
            error_class: self.error_class,
        };
        let delivery = DeliveryRow {
            tenant_id: self.tenant_id,
            id: self.id,
            subscription_id: self.subscription_id,
            event_seq: self.event_seq,
            event_kind: self.event_kind,
            node_id: self.node_id,
            generation: self.generation,
            webhook_id: self.webhook_id,
            state: self.state,
            attempts: self.attempts,
            next_attempt_at: self.next_attempt_at,
            created_at: self.created_at,
        }
        .into_delivery()?;
        Ok(DeliveryLogEntry {
            delivery,
            attempt: Some(attempt),
        })
    }
}

fn corrupt(what: &str) -> AppError {
    AppError::internal(format!("webhook delivery: bad {what}"))
}

fn to_i32(value: u32, what: &str) -> Result<i32, AppError> {
    i32::try_from(value).map_err(|_| AppError::invalid(format!("{what} out of range")))
}

/// A log entry's position: its attempt's time in microseconds, delivery ID and attempt number,
/// newest first. Every entry [`PgTx::log`] returns has an attempt; the delivery's creation time
/// stands in only for an entry built elsewhere without one.
fn log_cursor(entry: &DeliveryLogEntry) -> PageCursor {
    let (at, number) = entry
        .attempt
        .as_ref()
        .map_or_else(|| (entry.delivery.created_at, 0), |a| (a.at, a.number));
    let micros = at.unix_timestamp_nanos() / 1000;
    PageCursor(format!("{micros}|{}|{number}", entry.delivery.id))
}

fn parse_log_cursor(cursor: &PageCursor) -> Result<(Timestamp, Uuid, i32), AppError> {
    let bad = || AppError::invalid("the page cursor is malformed");
    let mut parts = cursor.0.splitn(3, '|');
    let micros: i128 = parts.next().ok_or_else(bad)?.parse().map_err(|_| bad())?;
    let id: Uuid = parts.next().ok_or_else(bad)?.parse().map_err(|_| bad())?;
    let number: i32 = parts.next().ok_or_else(bad)?.parse().map_err(|_| bad())?;
    let at = Timestamp::from_unix_timestamp_nanos(micros * 1000).map_err(|_| bad())?;
    Ok((at, id, number))
}

#[async_trait]
impl WebhookDeliveryRepo for PgTx {
    /// Generation 0 of an event a tenant move imported (`events.moved_in`) is never inserted:
    /// the source shard dispatched it before the move. A dispatch window can hold such events
    /// next to the tenant's new ones, and subscriptions or node facts may have changed since,
    /// so this check, not the copied deliveries, keeps them from being sent again. Replays
    /// (generation 1 and later) are explicit and allowed.
    async fn insert_new(&mut self, delivery: &WebhookDelivery) -> Result<bool, AppError> {
        let inserted = sqlx::query!(
            "INSERT INTO webhook_deliveries (tenant_id, id, subscription_id, event_seq,
                 event_kind, node_id, generation, webhook_id, state, attempts, next_attempt_at,
                 created_at, updated_at)
             SELECT $1::uuid, $2::uuid, $3::uuid, $4::bigint, $5::text, $6::uuid, $7::int,
                    $8::text, $9::text, $10::int, $11::timestamptz, $12::timestamptz,
                    $12::timestamptz
             WHERE $7 > 0 OR NOT EXISTS (
                 SELECT 1 FROM events e WHERE e.tenant_id = $1 AND e.seq = $4 AND e.moved_in)
             ON CONFLICT (tenant_id, subscription_id, event_seq, generation) DO NOTHING",
            delivery.tenant.as_uuid(),
            delivery.id.as_uuid(),
            delivery.subscription.as_uuid(),
            delivery.event_seq.0,
            delivery.event_kind.as_str(),
            delivery.node.as_ref().map(NodeId::as_uuid),
            to_i32(delivery.generation, "generation")?,
            delivery.webhook_id.as_str(),
            delivery.state.as_str(),
            to_i32(delivery.attempts, "attempts")?,
            delivery.next_attempt_at,
            delivery.created_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(inserted.rows_affected() == 1)
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: DeliveryId,
    ) -> Result<Option<WebhookDelivery>, AppError> {
        let row = sqlx::query_as!(
            DeliveryRow,
            "SELECT tenant_id, id, subscription_id, event_seq, event_kind, node_id, generation,
                    webhook_id, state, attempts, next_attempt_at, created_at
             FROM webhook_deliveries WHERE tenant_id = $1 AND id = $2
             FOR UPDATE",
            tenant.as_uuid(),
            id.as_uuid(),
        )
        .fetch_optional(self.conn())
        .await
        .map_err(db_err)?;
        row.map(DeliveryRow::into_delivery).transpose()
    }

    async fn update(&mut self, delivery: &WebhookDelivery) -> Result<(), AppError> {
        sqlx::query!(
            "UPDATE webhook_deliveries
             SET state = $3, attempts = $4, next_attempt_at = $5, updated_at = now()
             WHERE tenant_id = $1 AND id = $2",
            delivery.tenant.as_uuid(),
            delivery.id.as_uuid(),
            delivery.state.as_str(),
            to_i32(delivery.attempts, "attempts")?,
            delivery.next_attempt_at,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn record_attempt(&mut self, attempt: &WebhookAttempt) -> Result<(), AppError> {
        sqlx::query!(
            "INSERT INTO webhook_attempts (tenant_id, delivery_id, attempt, attempted_at,
                 status, response_code, error_class)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
            attempt.tenant.as_uuid(),
            attempt.delivery.as_uuid(),
            to_i32(attempt.number, "attempt")?,
            attempt.at,
            attempt.status.as_str(),
            attempt.response_code.map(i32::from),
            attempt.error_class.as_deref(),
        )
        .execute(self.conn())
        .await
        .map_err(|e| match e {
            sqlx::Error::Database(db) if db.is_unique_violation() => {
                AppError::conflict("this attempt is already recorded")
            }
            other => db_err(other),
        })?;
        Ok(())
    }

    async fn log(
        &mut self,
        tenant: TenantId,
        subscription: WebhookId,
        page: &PageRequest,
    ) -> Result<Page<DeliveryLogEntry>, AppError> {
        // Attempts only: a delivery whose first attempt is still queued has no line, so every
        // page holds up to `page.limit` lines. The order is on the attempt's time, which no
        // index serves: each page sorts the subscription's attempts, bounded by retention (C20).
        let after = page.after.as_ref().map(parse_log_cursor).transpose()?;
        let rows = sqlx::query_as!(
            LogRow,
            r#"SELECT d.tenant_id, d.id, d.subscription_id, d.event_seq, d.event_kind, d.node_id,
                      d.generation, d.webhook_id, d.state, d.attempts, d.next_attempt_at,
                      d.created_at, a.attempt, a.attempted_at, a.status AS attempt_status,
                      a.response_code, a.error_class
               FROM webhook_deliveries d
               JOIN webhook_attempts a ON a.tenant_id = d.tenant_id AND a.delivery_id = d.id
               WHERE d.tenant_id = $1 AND d.subscription_id = $2
                 AND ($3::timestamptz IS NULL
                      OR (a.attempted_at, d.id, a.attempt) < ($3, $4::uuid, $5::int))
               ORDER BY a.attempted_at DESC, d.id DESC, a.attempt DESC
               LIMIT $6"#,
            tenant.as_uuid(),
            subscription.as_uuid(),
            after.map(|(at, _, _)| at),
            after.map(|(_, id, _)| id),
            after.map(|(_, _, number)| number),
            i64::from(page.limit) + 1,
        )
        .fetch_all(self.conn())
        .await
        .map_err(db_err)?;
        let mut entries = rows
            .into_iter()
            .map(LogRow::into_entry)
            .collect::<Result<Vec<_>, _>>()?;
        let more = entries.len() > page.limit_usize();
        entries.truncate(page.limit_usize());
        let next = more.then(|| entries.last().map(log_cursor)).flatten();
        Ok(Page {
            items: entries,
            next,
        })
    }

    async fn abandon_open(
        &mut self,
        tenant: TenantId,
        subscription: WebhookId,
    ) -> Result<u64, AppError> {
        let abandoned = sqlx::query!(
            "UPDATE webhook_deliveries
             SET state = 'abandoned', next_attempt_at = NULL, updated_at = now()
             WHERE tenant_id = $1 AND subscription_id = $2 AND state = 'pending'",
            tenant.as_uuid(),
            subscription.as_uuid(),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(abandoned.rows_affected())
    }

    async fn has_failing(
        &mut self,
        tenant: TenantId,
        subscription: WebhookId,
        except: DeliveryId,
    ) -> Result<bool, AppError> {
        let failing = sqlx::query_scalar!(
            r#"SELECT EXISTS (
                 SELECT 1 FROM webhook_deliveries
                 WHERE tenant_id = $1 AND subscription_id = $2 AND id <> $3
                   AND state = 'pending' AND attempts > 0) AS "failing!""#,
            tenant.as_uuid(),
            subscription.as_uuid(),
            except.as_uuid(),
        )
        .fetch_one(self.conn())
        .await
        .map_err(db_err)?;
        Ok(failing)
    }

    /// Only tenants `active` on this shard, through the tenant gate (phase 8, T5; see
    /// `residency.rs`).
    async fn delete_before(&mut self, before: Timestamp, limit: u32) -> Result<u64, AppError> {
        // Attempts go with their delivery (`ON DELETE CASCADE`).
        let deleted = sqlx::query!(
            "DELETE FROM webhook_deliveries
             WHERE (tenant_id, id) IN (
                 SELECT p.tenant_id, p.id FROM (
                     SELECT tenant_id, id FROM webhook_deliveries
                     WHERE created_at < $1
                       AND tenant_id IN (SELECT tenant_id FROM tenant_residency
                                         WHERE state = 'active')
                     LIMIT $2) p
                 WHERE rustdrive_gate_tenant(p.tenant_id, false))",
            before,
            i64::from(limit),
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(deleted.rows_affected())
    }

    async fn dispatch_position(&mut self) -> Result<Option<EventSeq>, AppError> {
        let after =
            sqlx::query_scalar!("SELECT after_seq FROM webhook_dispatch_state WHERE singleton")
                .fetch_optional(self.conn())
                .await
                .map_err(db_err)?;
        Ok(after.flatten().map(EventSeq))
    }

    async fn set_dispatch_position(&mut self, after: EventSeq) -> Result<(), AppError> {
        sqlx::query!(
            "INSERT INTO webhook_dispatch_state (singleton, after_seq, updated_at)
             VALUES (true, $1, now())
             ON CONFLICT (singleton) DO UPDATE SET after_seq = $1, updated_at = now()",
            after.0,
        )
        .execute(self.conn())
        .await
        .map_err(db_err)?;
        Ok(())
    }
}
