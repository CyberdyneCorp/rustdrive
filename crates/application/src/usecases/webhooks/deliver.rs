//! One delivery attempt per `webhook.deliver` job: the owner's authorization, the signed
//! request through the egress guard, the retry schedule and the failure window (decision C10).
//!
//! A job names a delivery and an attempt number (1 when omitted). It runs in three steps, and
//! no transaction stays open across a network call:
//!
//! 1. **Load** (read-only transaction): the delivery, if it is still pending and waiting for
//!    exactly this attempt (so a job that runs twice sends once); the subscription, the event
//!    and the tenant's egress allowlist. A disabled subscription or a purged event abandons the
//!    delivery.
//! 2. **Attempt**: the owner's roles from the `RoleDirectory`; an owner without
//!    `drive.webhooks.manage` or who cannot read the event now (as the change feed decides: a
//!    quota event needs `drive.admin.quotas` or to be the user it names) is
//!    `skipped_unauthorized` and nothing is sent. Otherwise the secret is opened (its own
//!    read-only transaction, so no row stays locked across a KMS call) and one signed POST goes
//!    through the `EgressClient`. An unreachable directory or graph fails the job, so the job
//!    queue retries it: authorization never fails open, nor shut on an outage.
//! 3. **Record** (one transaction): the attempt, the delivery's new state and, after a
//!    failure, either the next attempt's job (30 s, 2 min, 10 min, 30 min, 1 h, then hourly)
//!    or, once the subscription has failed for `webhooks.failure_window_hours`, its disabling:
//!    status `disabled`, reason `delivery_failures`, open deliveries abandoned and a
//!    `webhook.disabled` audit event. An egress refusal is `blocked_egress` and is never
//!    retried.
//!
//! The failure run (`failing_since`): a 2xx ends it. A delivery that ends otherwise
//! (skipped, blocked, abandoned) ends it too when no other delivery of the subscription is
//! still failing, and a delivery's first failure starts a new run when none is, so a run that
//! ended without a success never disables the subscription days later.
//!
//! The handler succeeds its own job after a failed attempt: the job queue's backoff covers only
//! infrastructure errors. The kind gets [`infra_attempts`] tries, enough to ride out an outage
//! as long as the failure window; on the last one an infrastructure error abandons the delivery
//! and dead-letters the job with the cause, so no delivery stays pending without a job.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::webhook::failure_window_elapsed;
use rustdrive_domain::{
    AttemptStatus, DeliveryId, DeliveryState, DisabledReason, EgressAllowlist, Event, EventKind,
    EventSeq, FeedVisibility, JobId, NewEvent, Permission, Scope, SubjectId, TenantId, Timestamp,
    Webhook, WebhookAttempt, WebhookDelivery, WebhookId, WebhookStatus, retry_delay,
};
use serde_json::json;
use uuid::Uuid;

use super::WebhookSettings;
use super::sign;
use crate::content::ContentKeys;
use crate::context::RequestContext;
use crate::error::AppError;
use crate::jobs::{Backoff, JobError, JobHandler};
use crate::metrics;
use crate::ports::egress_client::{EgressError, EgressMethod, EgressRequest, EgressResponse};
use crate::ports::event_reader::{EventQuery, quota_subject};
use crate::ports::job_queue::{Job, NewJob};
use crate::ports::{AuthzPort, Clock, EgressClient, IdGen, RoleDirectory};
use crate::uow::{Tx, UnitOfWork};
use crate::webhooks::secret::{self, SealedSecret, WebhookSecret};

/// What the delivery job needs.
#[derive(Debug, Clone)]
pub struct DeliveryPorts {
    pub uow: Arc<dyn UnitOfWork>,
    pub authz: Arc<dyn AuthzPort>,
    pub keys: ContentKeys,
    pub clock: Arc<dyn Clock>,
    pub ids: Arc<dyn IdGen>,
    pub egress: Arc<dyn EgressClient>,
    pub roles: Arc<dyn RoleDirectory>,
    pub settings: WebhookSettings,
}

/// The `webhook.deliver` job handler.
#[derive(Debug)]
pub struct DeliverJob {
    ports: DeliveryPorts,
}

impl DeliverJob {
    pub const KIND: &'static str = "webhook.deliver";

    pub fn new(ports: DeliveryPorts) -> Self {
        Self { ports }
    }
}

/// The job of attempt `number` (1 for the first) of `delivery`, due at `run_at`.
pub fn attempt_job(
    id: JobId,
    delivery: &WebhookDelivery,
    number: u32,
    run_at: Timestamp,
) -> NewJob {
    NewJob {
        id,
        tenant: delivery.tenant,
        kind: DeliverJob::KIND.to_owned(),
        payload: json!({ "delivery": delivery.id.to_string(), "attempt": number }),
        run_at,
        max_attempts: u32::MAX,
        dedup_key: Some(format!("{}:{number}", delivery.id)),
    }
}

#[async_trait]
impl JobHandler for DeliverJob {
    fn kind(&self) -> &str {
        Self::KIND
    }

    async fn run(&self, job: &Job) -> Result<(), JobError> {
        let attempt = AttemptRef::parse(job)?;
        match self.deliver(attempt).await {
            Ok(()) => Ok(()),
            Err(err) if job.attempts >= job.max_attempts => {
                self.give_up(attempt).await?;
                Err(JobError::permanent(format!(
                    "delivery abandoned after {} tries: {}: {}",
                    job.attempts,
                    err.code().as_str(),
                    err.detail()
                )))
            }
            Err(err) => Err(err.into()),
        }
    }
}

/// Tries the `webhook.deliver` kind gets: enough for the job queue's `backoff` between them to
/// span `window`, so an outage of the role directory, the graph, the KMS or the database as
/// long as the failure window loses no delivery.
pub fn infra_attempts(window: Duration, backoff: Backoff) -> u32 {
    let mut waited = Duration::ZERO;
    let mut tries: u32 = 1;
    while waited < window && tries < u32::MAX {
        waited += backoff.delay(tries);
        tries += 1;
    }
    tries
}

/// The delivery and attempt one job is for.
#[derive(Debug, Clone, Copy)]
struct AttemptRef {
    tenant: TenantId,
    delivery: DeliveryId,
    number: u32,
}

impl AttemptRef {
    fn parse(job: &Job) -> Result<Self, JobError> {
        let delivery = job.payload["delivery"]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
            .map(DeliveryId::from_uuid);
        // A first attempt may omit its number (`{"delivery": ..}`, as replays enqueue it).
        let number = match &job.payload["attempt"] {
            serde_json::Value::Null => Some(1),
            n => n.as_u64().and_then(|n| u32::try_from(n).ok()),
        }
        .filter(|n| *n >= 1);
        match (delivery, number) {
            (Some(delivery), Some(number)) => Ok(Self {
                tenant: job.tenant,
                delivery,
                number,
            }),
            _ => Err(JobError::permanent(
                "the payload names no delivery or attempt",
            )),
        }
    }

    /// Whether `delivery` still waits for this attempt.
    fn is_due(&self, delivery: &WebhookDelivery) -> bool {
        delivery.state == DeliveryState::Pending
            && delivery.attempts.saturating_add(1) == self.number
    }
}

/// What the load step found.
enum Loaded {
    /// The attempt already ran, or the delivery or subscription is gone.
    Nothing,
    /// The subscription is disabled or the event was purged.
    Abandon(WebhookId),
    Ready(Box<Ready>),
}

/// Everything an attempt needs, read before any network call.
struct Ready {
    tenant: TenantId,
    subscription: WebhookId,
    owner: SubjectId,
    target_url: String,
    webhook_id: String,
    event: Event,
    sealed: SealedSecret,
    allowlist: EgressAllowlist,
}

/// How an attempt ended.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Succeeded(u16),
    Failed {
        code: Option<u16>,
        class: &'static str,
    },
    Blocked(&'static str),
    Skipped,
    Abandoned,
}

impl Outcome {
    fn from_send(result: Result<EgressResponse, EgressError>) -> Self {
        match result {
            Ok(r) if (200..300).contains(&r.status) => Outcome::Succeeded(r.status),
            Ok(r) => Outcome::Failed {
                code: Some(r.status),
                class: "http_status",
            },
            Err(EgressError::Blocked(class)) => Outcome::Blocked(class.as_str()),
            Err(err) => Outcome::Failed {
                code: None,
                class: err.class(),
            },
        }
    }

    /// The recorded attempt; `None` for an abandoned delivery, which sends nothing.
    fn attempt(&self, at: AttemptRef, now: Timestamp) -> Option<WebhookAttempt> {
        let (status, response_code, error_class) = match self {
            Outcome::Succeeded(code) => (AttemptStatus::Succeeded, Some(*code), None),
            Outcome::Failed { code, class } => (AttemptStatus::Failed, *code, Some(*class)),
            Outcome::Blocked(class) => (AttemptStatus::BlockedEgress, None, Some(*class)),
            Outcome::Skipped => (AttemptStatus::SkippedUnauthorized, None, None),
            Outcome::Abandoned => return None,
        };
        Some(WebhookAttempt {
            tenant: at.tenant,
            delivery: at.delivery,
            number: at.number,
            at: now,
            status,
            response_code,
            error_class: error_class.map(str::to_owned),
        })
    }

    /// The delivery's state after this outcome; `None` after a failure (decided by the
    /// failure window).
    fn final_state(&self) -> Option<DeliveryState> {
        match self {
            Outcome::Succeeded(_) => Some(DeliveryState::Delivered),
            Outcome::Blocked(_) => Some(DeliveryState::BlockedEgress),
            Outcome::Skipped => Some(DeliveryState::SkippedUnauthorized),
            Outcome::Abandoned => Some(DeliveryState::Abandoned),
            Outcome::Failed { .. } => None,
        }
    }

    /// The `outcome` label of `rustdrive_webhook_deliveries_total`.
    fn label(&self) -> &'static str {
        match self {
            Outcome::Succeeded(_) => "succeeded",
            Outcome::Failed { .. } => "failed",
            Outcome::Blocked(_) => "blocked",
            Outcome::Skipped => "skipped",
            Outcome::Abandoned => "abandoned",
        }
    }
}

impl DeliverJob {
    /// The three steps of one attempt.
    async fn deliver(&self, at: AttemptRef) -> Result<(), AppError> {
        let (subscription, outcome) = match self.load(at).await? {
            Loaded::Nothing => return Ok(()),
            Loaded::Abandon(subscription) => (subscription, Outcome::Abandoned),
            Loaded::Ready(ready) => (ready.subscription, self.attempt(&ready).await?),
        };
        self.record(at, subscription, outcome).await
    }

    /// Abandons the delivery once its job's tries are used up by infrastructure errors.
    async fn give_up(&self, at: AttemptRef) -> Result<(), AppError> {
        let mut tx = self.ports.uow.begin().await?;
        let delivery = tx
            .webhook_deliveries()
            .get_for_update(at.tenant, at.delivery);
        let subscription = delivery.await?.map(|d| d.subscription);
        tx.rollback().await?;
        match subscription {
            Some(subscription) => self.record(at, subscription, Outcome::Abandoned).await,
            None => Ok(()),
        }
    }

    /// Step 1: reads what the attempt needs in a read-only transaction.
    async fn load(&self, at: AttemptRef) -> Result<Loaded, AppError> {
        let mut tx = self.ports.uow.begin().await?;
        let loaded = self.load_in(tx.as_mut(), at).await;
        tx.rollback().await?;
        loaded
    }

    /// The port reads a delivery only with its row lock: held for these plain reads alone,
    /// never across the KMS call that opens the secret.
    async fn load_in(&self, tx: &mut dyn Tx, at: AttemptRef) -> Result<Loaded, AppError> {
        let delivery = tx
            .webhook_deliveries()
            .get_for_update(at.tenant, at.delivery);
        let Some(delivery) = delivery.await?.filter(|d| at.is_due(d)) else {
            return Ok(Loaded::Nothing);
        };
        let Some(subscription) = tx.webhooks().get(at.tenant, delivery.subscription).await? else {
            return Ok(Loaded::Nothing);
        };
        let event = read_event(tx, at.tenant, delivery.event_seq).await?;
        let (Some(event), WebhookStatus::Active) = (event, subscription.status) else {
            return Ok(Loaded::Abandon(subscription.id));
        };
        let allowlist = tx.egress_settings().allowlist(at.tenant).await?;
        Ok(Loaded::Ready(Box::new(Ready {
            tenant: at.tenant,
            subscription: subscription.id,
            owner: subscription.owner,
            target_url: subscription.target_url.as_str().to_owned(),
            webhook_id: delivery.webhook_id,
            event,
            sealed: SealedSecret {
                ciphertext: subscription.sealed_secret,
                kek_version: subscription.kek_version,
            },
            allowlist,
        })))
    }

    /// Step 2: authorizes the owner and, if allowed, sends the signed request.
    async fn attempt(&self, ready: &Ready) -> Result<Outcome, AppError> {
        if !self.owner_may_receive(ready).await? {
            return Ok(Outcome::Skipped);
        }
        let secret = self.open_secret(ready).await?;
        let body = sign::body(&ready.event)?;
        let now = self.ports.clock.now();
        let headers = sign::headers(&secret.key()?, &ready.webhook_id, now, &body);
        let request = EgressRequest {
            allowlist: ready.allowlist.clone(),
            method: EgressMethod::Post,
            url: ready.target_url.clone(),
            headers,
            body,
        };
        Ok(Outcome::from_send(self.ports.egress.send(request).await))
    }

    /// The subscription's secret, unwrapped with the tenant KEK in a read-only transaction.
    async fn open_secret(&self, ready: &Ready) -> Result<WebhookSecret, AppError> {
        let mut tx = self.ports.uow.begin().await?;
        let key = (ready.tenant, ready.subscription);
        let opened = secret::open(&self.ports.keys, tx.tenants(), key, &ready.sealed).await;
        tx.rollback().await?;
        opened
    }

    /// Whether the owner still holds `drive.webhooks.manage` and can read the event now: a
    /// quota event when they hold `drive.admin.quotas` or are the user it names (quotas Q14),
    /// any other when they can read its node.
    async fn owner_may_receive(&self, ready: &Ready) -> Result<bool, AppError> {
        let grant = self
            .ports
            .roles
            .roles_of(ready.tenant, &ready.owner)
            .await?;
        if !grant.permissions.contains(&Permission::ManageWebhooks) {
            return Ok(false);
        }
        if ready.event.kind.feed_visibility() == FeedVisibility::Quota {
            let named = quota_subject(&ready.event) == Some(ready.owner.as_str());
            return Ok(named || grant.permissions.contains(&Permission::AdminQuotas));
        }
        let ctx = RequestContext {
            install_permissions: std::collections::BTreeSet::new(),
            tenant: ready.tenant,
            subject: ready.owner.clone(),
            roles: grant.roles,
            permissions: grant.permissions,
            scopes: BTreeSet::from([Scope::Read]),
            request_id: None,
        };
        owner_reads(&self.ports, &ctx, &ready.event).await
    }

    /// Step 3: records the attempt and its consequences in one transaction. Locks the
    /// subscription before the delivery, as disabling a subscription does.
    async fn record(
        &self,
        at: AttemptRef,
        subscription: WebhookId,
        outcome: Outcome,
    ) -> Result<(), AppError> {
        let mut tx = self.ports.uow.begin().await?;
        let subscription = tx.webhooks().get_for_update(at.tenant, subscription);
        let Some(mut subscription) = subscription.await? else {
            return tx.rollback().await;
        };
        let delivery = tx
            .webhook_deliveries()
            .get_for_update(at.tenant, at.delivery);
        let Some(mut delivery) = delivery.await?.filter(|d| at.is_due(d)) else {
            return tx.rollback().await;
        };
        let now = self.ports.clock.now();
        if let Some(attempt) = outcome.attempt(at, now) {
            tx.webhook_deliveries().record_attempt(&attempt).await?;
            delivery.attempts = at.number;
        }
        let disabled = match outcome.final_state() {
            Some(state) => {
                delivery.state = state;
                delivery.next_attempt_at = None;
                tx.webhook_deliveries().update(&delivery).await?;
                end_run(tx.as_mut(), &mut subscription, &delivery, now).await?;
                false
            }
            None => {
                self.after_failure(tx.as_mut(), &mut subscription, &mut delivery, now)
                    .await?
            }
        };
        tx.commit().await?;
        metrics::record_webhook_delivery(outcome.label(), disabled);
        Ok(())
    }

    /// Schedules the next attempt, or disables the subscription once it has failed for the
    /// failure window; `true` when it disabled it.
    async fn after_failure(
        &self,
        tx: &mut dyn Tx,
        subscription: &mut Webhook,
        delivery: &mut WebhookDelivery,
        now: Timestamp,
    ) -> Result<bool, AppError> {
        let since = failure_run_start(tx, subscription, delivery, now).await?;
        if failure_window_elapsed(since, now, self.ports.settings.failure_window) {
            disable(tx, subscription, delivery, now).await?;
            return Ok(true);
        }
        let next = now + retry_delay(delivery.attempts);
        delivery.next_attempt_at = Some(next);
        tx.webhook_deliveries().update(delivery).await?;
        let id = JobId::from_uuid(self.ports.ids.next());
        let job = attempt_job(id, delivery, delivery.attempts + 1, next);
        tx.jobs().enqueue(&job).await?;
        Ok(false)
    }
}

/// The event at `seq`, if it is still retained.
async fn read_event(
    tx: &mut dyn Tx,
    tenant: TenantId,
    seq: EventSeq,
) -> Result<Option<Event>, AppError> {
    let query = EventQuery {
        tenant,
        after: EventSeq(seq.0.saturating_sub(1)),
        up_to: seq,
        drives: None,
        visible_to: None,
        quota: None,
        limit: 1,
    };
    Ok(tx.event_reader().read(&query).await?.into_iter().next())
}

/// Whether `ctx` may see `event` now, as the change feed decides: a drive event, not of a
/// quarantined node, in a drive the caller reads whole or of a node the caller reads (a node
/// that no longer exists is unreadable).
async fn owner_reads(
    ports: &DeliveryPorts,
    ctx: &RequestContext,
    event: &Event,
) -> Result<bool, AppError> {
    let Some(drive) = event.drive else {
        return Ok(false);
    };
    let node = match event.node {
        Some(id) => {
            let mut tx = ports.uow.begin().await?;
            let quarantined = tx.tree().quarantined_among(ctx.tenant, &[id]).await?;
            let node = tx.tree().get(ctx.tenant, id).await?;
            tx.rollback().await?;
            if !quarantined.is_empty() {
                return Ok(false);
            }
            node
        }
        None => None,
    };
    if ports.authz.drive_access(ctx, drive).await?.is_some() {
        return Ok(true);
    }
    let Some(node) = node else {
        return Ok(false);
    };
    let readable = ports.authz.readable_nodes(ctx, &[node]).await?;
    Ok(readable.first().copied().unwrap_or(false))
}

/// Whether another delivery of the subscription is still failing.
async fn others_failing(
    tx: &mut dyn Tx,
    subscription: &Webhook,
    delivery: &WebhookDelivery,
) -> Result<bool, AppError> {
    tx.webhook_deliveries()
        .has_failing(subscription.tenant, subscription.id, delivery.id)
        .await
}

/// Sets the subscription's `failing_since`.
async fn set_failing_since(
    tx: &mut dyn Tx,
    subscription: &mut Webhook,
    since: Option<Timestamp>,
    now: Timestamp,
) -> Result<(), AppError> {
    subscription.failing_since = since;
    subscription.updated_at = now;
    tx.webhooks().update(subscription).await?;
    Ok(())
}

/// After `delivery` ended: a success ends the subscription's failure run, and so does any other
/// end once no other delivery is still failing.
async fn end_run(
    tx: &mut dyn Tx,
    subscription: &mut Webhook,
    delivery: &WebhookDelivery,
    now: Timestamp,
) -> Result<(), AppError> {
    if subscription.failing_since.is_none() {
        return Ok(());
    }
    if delivery.state == DeliveryState::Delivered
        || !others_failing(tx, subscription, delivery).await?
    {
        set_failing_since(tx, subscription, None, now).await?;
    }
    Ok(())
}

/// When the failure run that `delivery`'s failure at `now` belongs to started. A delivery that
/// failed before is part of the current run; a first failure joins it only while another
/// delivery is still failing, and otherwise starts a new one (the old run ended without a
/// success: a skip, a refusal, an abandoned or dead-lettered delivery).
async fn failure_run_start(
    tx: &mut dyn Tx,
    subscription: &mut Webhook,
    delivery: &WebhookDelivery,
    now: Timestamp,
) -> Result<Timestamp, AppError> {
    if let Some(since) = subscription.failing_since
        && (delivery.attempts > 1 || others_failing(tx, subscription, delivery).await?)
    {
        return Ok(since);
    }
    set_failing_since(tx, subscription, Some(now), now).await?;
    Ok(now)
}

/// Disables `subscription` after sustained failures: abandons `delivery` and every other open
/// delivery, and writes the `webhook.disabled` audit event.
async fn disable(
    tx: &mut dyn Tx,
    subscription: &mut Webhook,
    delivery: &mut WebhookDelivery,
    now: Timestamp,
) -> Result<(), AppError> {
    subscription.status = WebhookStatus::Disabled;
    subscription.disabled_reason = Some(DisabledReason::DeliveryFailures);
    subscription.updated_at = now;
    tx.webhooks().update(subscription).await?;
    delivery.state = DeliveryState::Abandoned;
    delivery.next_attempt_at = None;
    tx.webhook_deliveries().update(delivery).await?;
    tx.webhook_deliveries()
        .abandon_open(subscription.tenant, subscription.id)
        .await?;
    // The fields of every subscription event (as the API's own `webhook.disabled` writes them),
    // with no actor: the system disabled it.
    let event = NewEvent::new(subscription.tenant, EventKind::WebhookDisabled, None)
        .field("subscription_id", subscription.id.to_string())
        .field("owner", subscription.owner.as_str())
        .field("target_host", subscription.target_url.host())
        .field("reason", DisabledReason::DeliveryFailures.as_str());
    tx.events().append(&event).await?;
    Ok(())
}
