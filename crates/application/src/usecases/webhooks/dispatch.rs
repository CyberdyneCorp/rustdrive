//! The `webhooks.dispatch` singleton (decision C9): matches committed events to active
//! subscriptions and inserts their deliveries, one transaction per batch.
//!
//! One cluster-wide dispatcher reads the log after its position (`webhook_dispatch_state`) up
//! to the safe watermark, in windows of at most [`BATCH`] sequence numbers (so at most
//! [`BATCH`] events). For each tenant with a deliverable event in the window and an active
//! subscription it matches every event after the subscription's `start_seq` against the
//! filter, inserts the delivery (`ON CONFLICT DO NOTHING`), enqueues the first
//! `webhook.deliver` job only for the deliveries it inserted, and advances the position, all
//! in the window's transaction. A dispatcher killed mid-batch therefore leaves nothing behind,
//! and one that runs a window again (a restart, a second leader) enqueues no second job.
//!
//! The first run starts at the current watermark: subscriptions never receive a backlog.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{
    DeliveryId, DeliveryState, Event, EventFacts, EventKind, EventSeq, JobId, Node, NodeId,
    TenantId, Timestamp, Webhook, WebhookDelivery, webhook_id,
};

use rustdrive_domain::webhook::deliverable;

use super::deliver::attempt_job;
use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::event_reader::EventQuery;
use crate::ports::singleton_lock::SingletonGuard;
use crate::ports::{Clock, IdGen};
use crate::uow::{Tx, UnitOfWork};

/// Sequence numbers (and so, at most, events) one transaction dispatches.
pub const BATCH: u16 = 1000;

/// The `webhooks.dispatch` singleton.
pub struct Dispatcher {
    uow: Arc<dyn UnitOfWork>,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGen>,
    interval: Duration,
}

impl fmt::Debug for Dispatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dispatcher")
            .field("interval", &self.interval)
            .finish_non_exhaustive()
    }
}

impl Dispatcher {
    pub const NAME: &'static str = "webhooks.dispatch";

    /// `interval` is the pause between ticks once caught up (`webhooks.dispatch_interval_ms`).
    pub fn new(
        uow: Arc<dyn UnitOfWork>,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGen>,
        interval: Duration,
    ) -> Self {
        Self {
            uow,
            clock,
            ids,
            interval,
        }
    }

    /// Dispatches one window in one transaction. Returns whether the dispatcher is caught up.
    pub async fn dispatch_batch(&self) -> Result<bool, AppError> {
        let mut tx = self.uow.begin().await?;
        let up_to = tx.event_reader().safe_watermark().await?;
        let Some(after) = tx.webhook_deliveries().dispatch_position().await? else {
            // The first run: no backlog.
            tx.webhook_deliveries().set_dispatch_position(up_to).await?;
            tx.commit().await?;
            return Ok(true);
        };
        if after >= up_to {
            tx.rollback().await?;
            return Ok(true);
        }
        let end = EventSeq(up_to.0.min(after.0.saturating_add(i64::from(BATCH))));
        let window = Window { after, up_to: end };
        let tenants = tx
            .event_reader()
            .tenants_with_kinds(after, end, &deliverable_kinds())
            .await?;
        for tenant in tenants {
            self.dispatch_tenant(tx.as_mut(), tenant, window).await?;
        }
        tx.webhook_deliveries().set_dispatch_position(end).await?;
        tx.commit().await?;
        Ok(end == up_to)
    }

    /// Inserts the deliveries of `tenant`'s events in `window`, unless the shard does not hold
    /// the tenant: the dispatcher is a drain task, so it passes the tenant gate while the tenant
    /// is `fenced` (phase 8, T5), and a tenant that moved away was dispatched before it left.
    async fn dispatch_tenant(
        &self,
        tx: &mut dyn Tx,
        tenant: TenantId,
        window: Window,
    ) -> Result<(), AppError> {
        if !tx.gate_tenant(tenant, true).await? {
            return Ok(());
        }
        let subscriptions = tx.webhooks().active(tenant).await?;
        if subscriptions.is_empty() {
            return Ok(());
        }
        let query = EventQuery {
            tenant,
            after: window.after,
            up_to: window.up_to,
            drives: None,
            visible_to: None,
            quota: None,
            limit: BATCH,
        };
        let events: Vec<Event> = tx
            .event_reader()
            .read(&query)
            .await?
            .into_iter()
            .filter(|e| deliverable(e.kind))
            .collect();
        let facts = NodeFacts::load(tx, tenant, &subscriptions, &events).await?;
        for event in &events {
            for subscription in &subscriptions {
                if subscription.start_seq < event.seq
                    && subscription.filter.matches(&facts.of(event))
                {
                    self.insert(tx, subscription, event).await?;
                }
            }
        }
        Ok(())
    }

    /// Inserts generation 0 of `event`'s delivery to `subscription` and, if this call inserted
    /// it, enqueues its first attempt.
    async fn insert(
        &self,
        tx: &mut dyn Tx,
        subscription: &Webhook,
        event: &Event,
    ) -> Result<(), AppError> {
        let now = self.clock.now();
        let delivery = new_delivery(
            DeliveryId::from_uuid(self.ids.next()),
            subscription,
            event,
            now,
        );
        if tx.webhook_deliveries().insert_new(&delivery).await? {
            let job = attempt_job(JobId::from_uuid(self.ids.next()), &delivery, 1, now);
            tx.jobs().enqueue(&job).await?;
        }
        Ok(())
    }
}

#[async_trait]
impl SingletonTask for Dispatcher {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn interval(&self) -> Duration {
        self.interval
    }

    /// Dispatches window after window until caught up or the lock is lost.
    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        while !self.dispatch_batch().await? {
            if !guard.still_held().await {
                break;
            }
        }
        Ok(())
    }
}

/// The events `(after, up_to]` one transaction dispatches.
#[derive(Debug, Clone, Copy)]
struct Window {
    after: EventSeq,
    up_to: EventSeq,
}

/// Every kind webhooks may deliver: the kinds the feed shows to readers.
pub fn deliverable_kinds() -> Vec<EventKind> {
    EventKind::ALL
        .iter()
        .copied()
        .filter(|k| deliverable(*k))
        .collect()
}

/// The pending generation-0 delivery of `event` to `subscription`, due at `now`.
pub fn new_delivery(
    id: DeliveryId,
    subscription: &Webhook,
    event: &Event,
    now: Timestamp,
) -> WebhookDelivery {
    WebhookDelivery {
        id,
        tenant: subscription.tenant,
        subscription: subscription.id,
        event_seq: event.seq,
        event_kind: event.kind,
        node: event.node,
        generation: 0,
        webhook_id: webhook_id(subscription.id, event.seq),
        state: DeliveryState::Pending,
        attempts: 0,
        next_attempt_at: Some(now),
        created_at: now,
    }
}

/// What the filters of one batch need to know about its nodes: each node's lineage (itself,
/// then its ancestors) when a subscription filters on folders, and its current MIME type when
/// one filters on MIME types. Loaded once per batch; nothing when no filter needs it.
#[derive(Debug, Default)]
pub struct NodeFacts {
    lineages: BTreeMap<NodeId, Vec<NodeId>>,
    mime_types: BTreeMap<NodeId, String>,
}

impl NodeFacts {
    pub async fn load(
        tx: &mut dyn Tx,
        tenant: TenantId,
        subscriptions: &[Webhook],
        events: &[Event],
    ) -> Result<Self, AppError> {
        let nodes: BTreeSet<NodeId> = events.iter().filter_map(|e| e.node).collect();
        let mut facts = Self::default();
        if subscriptions.iter().any(|s| !s.filter.folders.is_empty()) {
            // One `ancestors` query per distinct node: `TreeRepo` has no batched lineage
            // lookup yet (a follow-up), and only tenants with a folder filter pay for it.
            for node in &nodes {
                let mut lineage = vec![*node];
                lineage.extend(tx.tree().ancestors(tenant, *node).await?.into_iter().rev());
                facts.lineages.insert(*node, lineage);
            }
        }
        if subscriptions
            .iter()
            .any(|s| !s.filter.mime_types.is_empty())
        {
            let ids: Vec<NodeId> = nodes.into_iter().collect();
            let found: Vec<Node> = tx.tree().get_many(tenant, &ids).await?;
            facts.mime_types = found
                .into_iter()
                .filter_map(|n| Some((n.id, n.mime_type?)))
                .collect();
        }
        Ok(facts)
    }

    /// The facts the filter of `event` reads: the event's own `mime_type` field wins over the
    /// node's current MIME type.
    pub fn of<'a>(&'a self, event: &'a Event) -> EventFacts<'a> {
        let node = event.node;
        let field = event.payload.get("mime_type").and_then(|v| v.as_str());
        EventFacts {
            kind: event.kind,
            drive: event.drive,
            lineage: node
                .and_then(|n| self.lineages.get(&n))
                .map_or(&[], Vec::as_slice),
            mime_type: field.or_else(|| {
                node.and_then(|n| self.mime_types.get(&n))
                    .map(String::as_str)
            }),
        }
    }
}
