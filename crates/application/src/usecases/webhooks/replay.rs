//! Replay from a feed cursor: a new generation and one `webhook.replay` job that walks the
//! events up to the watermark at the request (decision C11).
//!
//! [`replay_webhook`] needs `rustdrive:write`, `drive.webhooks.manage` and the subscription's
//! ownership (or a tenant admin acting with `rustdrive:admin`; anyone else gets 404), and an
//! active subscription (409 otherwise: a disabled one would abandon every delivery). In one
//! transaction it raises the subscription's `generation`, enqueues the [`ReplayJob`] and writes
//! the audited `webhook.replayed`. At most one replay per subscription is queued or running:
//! the job's dedup key names the subscription only, and a request while one is unfinished is
//! 409 and changes nothing, so a loop of replays cannot flood the job queue.
//!
//! The job walks the tenant's events in `(from, up_to]` in batches of [`BATCH`], one
//! transaction per batch, and inserts a delivery of the new generation for every event the
//! subscription's filter matches ([`event_matches`]), enqueueing a `webhook.deliver` job only
//! for the deliveries it inserted ([`insert_delivery`]): a retried job walks again and enqueues
//! nothing twice. Events before the subscription's `start_seq` were never its own and are not
//! replayed; events already purged by retention are gone. The delivery job re-checks the
//! owner's access before each attempt, so a replay never sends what the owner cannot read now.

use std::sync::Arc;

use async_trait::async_trait;
use rustdrive_domain::webhook::deliverable;
use rustdrive_domain::{
    DeliveryId, DeliveryState, Event, EventFacts, EventKind, EventSeq, JobId, NodeId, TenantId,
    Timestamp, Webhook, WebhookDelivery, WebhookId, WebhookStatus, webhook_id,
};
use serde_json::{Value, json};
use uuid::Uuid;

use super::deliver::DeliverJob;
use super::manage::{Lock, authorize_write, event, visible};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::jobs::{JobError, JobHandler};
use crate::ports::event_reader::EventQuery;
use crate::ports::job_queue::{Job, NewJob};
use crate::ports::{Clock, IdGen};
use crate::uow::{Tx, UnitOfWork};
use crate::usecases::Services;

/// Events read per transaction.
pub const BATCH: u16 = 1000;

/// A queued replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Replay {
    /// The generation its deliveries carry.
    pub generation: u32,
    /// The last event it may deliver: the safe watermark at the request.
    pub up_to: EventSeq,
}

/// Queues the redelivery of every matching event of subscription `id` after `from`, and writes
/// `webhook.replayed`. `from` comes from a verified feed cursor.
pub async fn replay_webhook(
    s: &Services,
    ctx: &RequestContext,
    id: WebhookId,
    from: EventSeq,
) -> Result<Replay, AppError> {
    authorize_write(s, ctx, "webhooks.replay").await?;
    let mut tx = s.uow.begin().await?;
    let mut webhook = visible(tx.as_mut(), ctx, id, Lock::ForUpdate).await?;
    if webhook.status != WebhookStatus::Active {
        return Err(AppError::conflict(
            "the subscription is disabled; enable it before replaying",
        ));
    }
    let up_to = tx.event_reader().safe_watermark().await?;
    webhook.generation += 1;
    webhook.updated_at = s.clock.now();
    tx.webhooks().update(&webhook).await?;
    let payload = ReplayPayload {
        subscription: webhook.id.as_uuid(),
        generation: webhook.generation,
        after: from.0,
        up_to: up_to.0,
    };
    let job = replay_job(s, ctx.tenant, payload);
    if tx.jobs().enqueue(&job).await? != job.id {
        tx.rollback().await?;
        return Err(AppError::conflict(
            "a replay of this subscription is still running; try again when it finishes",
        ));
    }
    let replayed = event(ctx, EventKind::WebhookReplayed, &webhook)
        .field("generation", webhook.generation)
        .field("from_seq", from.0)
        .field("up_to_seq", up_to.0);
    tx.events().append(&replayed).await?;
    tx.commit().await?;
    Ok(Replay {
        generation: webhook.generation,
        up_to,
    })
}

/// The `webhook.replay` job's payload:
/// `{"subscription": <id>, "generation": <n>, "after": <seq>, "upTo": <seq>}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReplayPayload {
    subscription: Uuid,
    generation: u32,
    /// Exclusive: the cursor's position.
    after: i64,
    /// Inclusive: the watermark at the request.
    up_to: i64,
}

impl ReplayPayload {
    fn to_json(self) -> Value {
        json!({
            "subscription": self.subscription,
            "generation": self.generation,
            "after": self.after,
            "upTo": self.up_to,
        })
    }

    fn parse(value: &Value) -> Option<Self> {
        Some(Self {
            subscription: value["subscription"].as_str()?.parse().ok()?,
            generation: u32::try_from(value["generation"].as_u64()?).ok()?,
            after: value["after"].as_i64()?,
            up_to: value["upTo"].as_i64()?,
        })
    }
}

/// The replay job; its dedup key, `webhook.replay:<subscription>`, keeps one unfinished replay
/// per subscription.
fn replay_job(s: &Services, tenant: TenantId, payload: ReplayPayload) -> NewJob {
    let dedup = format!("{}:{}", ReplayJob::KIND, payload.subscription);
    NewJob {
        id: JobId::from_uuid(s.ids.next()),
        tenant,
        kind: ReplayJob::KIND.to_owned(),
        payload: payload.to_json(),
        run_at: s.clock.now(),
        max_attempts: u32::MAX,
        dedup_key: Some(dedup),
    }
}

/// The `webhook.replay` job handler.
#[derive(Debug, Clone)]
pub struct ReplayJob {
    uow: Arc<dyn UnitOfWork>,
    ids: Arc<dyn IdGen>,
    clock: Arc<dyn Clock>,
}

impl ReplayJob {
    pub const KIND: &'static str = "webhook.replay";

    pub fn new(uow: Arc<dyn UnitOfWork>, ids: Arc<dyn IdGen>, clock: Arc<dyn Clock>) -> Self {
        Self { uow, ids, clock }
    }

    /// Inserts the deliveries of one batch after `after`; the position to continue from, or
    /// `None` when the walk is over (the range is done, or the subscription is gone or
    /// disabled).
    async fn batch(
        &self,
        tenant: TenantId,
        p: &ReplayPayload,
        after: EventSeq,
    ) -> Result<Option<EventSeq>, AppError> {
        let mut tx = self.uow.begin().await?;
        let id = WebhookId::from_uuid(p.subscription);
        let webhook = tx.webhooks().get(tenant, id).await?;
        let Some(webhook) = webhook.filter(|w| w.status == WebhookStatus::Active) else {
            tx.rollback().await?;
            return Ok(None);
        };
        let query = EventQuery {
            tenant,
            after: after.max(webhook.start_seq),
            up_to: EventSeq(p.up_to),
            drives: (!webhook.filter.drives.is_empty()).then(|| webhook.filter.drives.clone()),
            visible_to: None,
            quota: None,
            limit: BATCH,
        };
        let events = tx.event_reader().read(&query).await?;
        let stamp = Stamp {
            ids: &*self.ids,
            now: self.clock.now(),
            generation: p.generation,
        };
        for event in &events {
            if event_matches(tx.as_mut(), &webhook, event).await? {
                insert_delivery(tx.as_mut(), &webhook, event, &stamp).await?;
            }
        }
        tx.commit().await?;
        let full = events.len() == usize::from(BATCH);
        Ok(events.last().filter(|_| full).map(|e| e.seq))
    }
}

#[async_trait]
impl JobHandler for ReplayJob {
    fn kind(&self) -> &str {
        Self::KIND
    }

    async fn run(&self, job: &Job) -> Result<(), JobError> {
        let payload = ReplayPayload::parse(&job.payload)
            .ok_or_else(|| JobError::permanent("malformed webhook.replay payload"))?;
        let mut after = EventSeq(payload.after);
        while let Some(next) = self.batch(job.tenant, &payload, after).await? {
            after = next;
        }
        Ok(())
    }
}

/// Whether `webhook` receives `event`: a kind the feed shows to readers, after the
/// subscription's `start_seq`, passing its filter. The folder lineage and the MIME type are
/// looked up only when the filter needs them: the node's current ancestors, and the event's
/// `mime_type` field, else the node's current MIME type.
pub async fn event_matches(
    tx: &mut dyn Tx,
    webhook: &Webhook,
    event: &Event,
) -> Result<bool, AppError> {
    if event.seq <= webhook.start_seq || !deliverable(event.kind) {
        return Ok(false);
    }
    let filter = &webhook.filter;
    let lineage = match event.node {
        Some(node) if !filter.folders.is_empty() => lineage(tx, event.tenant, node).await?,
        _ => Vec::new(),
    };
    let mime = if filter.mime_types.is_empty() {
        None
    } else {
        mime_type(tx, event).await?
    };
    Ok(filter.matches(&EventFacts {
        kind: event.kind,
        drive: event.drive,
        lineage: &lineage,
        mime_type: mime.as_deref(),
    }))
}

/// `node` followed by its current ancestors up to the drive root.
async fn lineage(tx: &mut dyn Tx, tenant: TenantId, node: NodeId) -> Result<Vec<NodeId>, AppError> {
    let mut ancestors = tx.tree().ancestors(tenant, node).await?;
    ancestors.push(node);
    ancestors.reverse();
    Ok(ancestors)
}

/// The event's `mime_type` field, else its node's current MIME type.
async fn mime_type(tx: &mut dyn Tx, event: &Event) -> Result<Option<String>, AppError> {
    if let Some(mime) = event.payload.get("mime_type").and_then(|v| v.as_str()) {
        return Ok(Some(mime.to_owned()));
    }
    let Some(node) = event.node else {
        return Ok(None);
    };
    let node = tx.tree().get(event.tenant, node).await?;
    Ok(node.and_then(|n| n.mime_type))
}

/// What every delivery of one batch shares.
#[derive(Debug, Clone, Copy)]
pub struct Stamp<'a> {
    pub ids: &'a dyn IdGen,
    pub now: Timestamp,
    pub generation: u32,
}

/// Inserts `event`'s delivery to `webhook` in `stamp.generation` unless it exists, and enqueues
/// its first `webhook.deliver` attempt only when this call inserted it. Returns whether it did.
pub async fn insert_delivery(
    tx: &mut dyn Tx,
    webhook: &Webhook,
    event: &Event,
    stamp: &Stamp<'_>,
) -> Result<bool, AppError> {
    let delivery = WebhookDelivery {
        id: DeliveryId::from_uuid(stamp.ids.next()),
        tenant: webhook.tenant,
        subscription: webhook.id,
        event_seq: event.seq,
        event_kind: event.kind,
        node: event.node,
        generation: stamp.generation,
        webhook_id: webhook_id(webhook.id, event.seq),
        state: DeliveryState::Pending,
        attempts: 0,
        next_attempt_at: Some(stamp.now),
        created_at: stamp.now,
    };
    if !tx.webhook_deliveries().insert_new(&delivery).await? {
        return Ok(false);
    }
    let job = deliver_job(JobId::from_uuid(stamp.ids.next()), &delivery, stamp.now);
    tx.jobs().enqueue(&job).await?;
    Ok(true)
}

/// One `webhook.deliver` attempt of `delivery`, due at `run_at`. The payload names the
/// delivery (`{"delivery": "<id>"}`; the tenant is the job's). No dedup key: the next attempt
/// is enqueued while the current one still runs.
pub fn deliver_job(id: JobId, delivery: &WebhookDelivery, run_at: Timestamp) -> NewJob {
    NewJob {
        id,
        tenant: delivery.tenant,
        kind: DeliverJob::KIND.to_owned(),
        payload: json!({ "delivery": delivery.id.as_uuid() }),
        run_at,
        max_attempts: u32::MAX,
        dedup_key: None,
    }
}

#[cfg(test)]
#[path = "replay_tests.rs"]
mod tests;
