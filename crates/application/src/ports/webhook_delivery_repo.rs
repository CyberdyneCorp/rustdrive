//! Webhook deliveries, their attempts and the dispatcher's position (`webhook_deliveries`,
//! `webhook_attempts`, `webhook_dispatch_state`; phase 5 C9–C11, C20). Reached through
//! [`crate::uow::Tx::webhook_deliveries`]; the Postgres adapter is W2-WEBHOOKS'.

use async_trait::async_trait;
use rustdrive_domain::{
    DeliveryId, EventSeq, TenantId, Timestamp, WebhookAttempt, WebhookDelivery, WebhookId,
};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

/// One line of the delivery log: a delivery and one of its attempts. [`WebhookDeliveryRepo::log`]
/// always sets `attempt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryLogEntry {
    pub delivery: WebhookDelivery,
    pub attempt: Option<WebhookAttempt>,
}

#[async_trait]
pub trait WebhookDeliveryRepo: Send {
    /// Inserts the delivery unless one exists for its `(subscription, event, generation)`
    /// (`ON CONFLICT DO NOTHING`). Returns whether this call inserted it: only then does the
    /// caller enqueue its `webhook.deliver` job, so a restarted dispatcher never enqueues twice.
    async fn insert_new(&mut self, delivery: &WebhookDelivery) -> Result<bool, AppError>;

    /// The delivery, locked until the transaction ends (the delivery job's attempt).
    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: DeliveryId,
    ) -> Result<Option<WebhookDelivery>, AppError>;

    /// Replaces state, attempts and `next_attempt_at`.
    async fn update(&mut self, delivery: &WebhookDelivery) -> Result<(), AppError>;

    async fn record_attempt(&mut self, attempt: &WebhookAttempt) -> Result<(), AppError>;

    /// The subscription's log, newest first: one entry per attempt. A delivery whose first
    /// attempt is still queued has no entry, so a page holds up to `page.limit` entries.
    async fn log(
        &mut self,
        tenant: TenantId,
        subscription: WebhookId,
        page: &PageRequest,
    ) -> Result<Page<DeliveryLogEntry>, AppError>;

    /// Marks the subscription's pending deliveries `abandoned` (it was disabled). Returns how
    /// many.
    async fn abandon_open(
        &mut self,
        tenant: TenantId,
        subscription: WebhookId,
    ) -> Result<u64, AppError>;

    /// Whether a pending delivery of the subscription other than `except` has failed at least
    /// once (`attempts > 0`): the subscription's failure run goes on (decision C10).
    async fn has_failing(
        &mut self,
        tenant: TenantId,
        subscription: WebhookId,
        except: DeliveryId,
    ) -> Result<bool, AppError>;

    /// Deletes up to `limit` deliveries created before `before`, with their attempts, in any
    /// tenant (the `webhooks.retention` singleton). Returns how many deliveries.
    async fn delete_before(&mut self, before: Timestamp, limit: u32) -> Result<u64, AppError>;

    /// Where the cluster-wide dispatcher resumes; `None` before its first run. Cross-tenant.
    async fn dispatch_position(&mut self) -> Result<Option<EventSeq>, AppError>;

    /// Records the dispatcher's position, in the transaction that inserted the batch's
    /// deliveries. Cross-tenant.
    async fn set_dispatch_position(&mut self, after: EventSeq) -> Result<(), AppError>;
}
