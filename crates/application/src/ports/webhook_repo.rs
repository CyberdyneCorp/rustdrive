//! Webhook subscriptions (`webhook_subscriptions`, phase 5 C8). Reached through
//! [`crate::uow::Tx::webhooks`]; the Postgres adapter is W2-WEBHOOKS'.

use async_trait::async_trait;
use rustdrive_domain::{SubjectId, TenantId, Webhook, WebhookId};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

#[async_trait]
pub trait WebhookRepo: Send {
    async fn insert(&mut self, webhook: &Webhook) -> Result<(), AppError>;

    async fn get(&mut self, tenant: TenantId, id: WebhookId) -> Result<Option<Webhook>, AppError>;

    /// [`Self::get`], locking the row until the transaction ends (updates, replays, the
    /// delivery job's failure bookkeeping).
    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: WebhookId,
    ) -> Result<Option<Webhook>, AppError>;

    /// Newest first; only `owner`'s when given (a tenant admin lists every subscription).
    async fn list(
        &mut self,
        tenant: TenantId,
        owner: Option<&SubjectId>,
        page: &PageRequest,
    ) -> Result<Page<Webhook>, AppError>;

    /// Replaces every mutable field (target, filter, secret, status, reason, `failing_since`,
    /// generation, `updated_at`). Returns whether the row exists.
    async fn update(&mut self, webhook: &Webhook) -> Result<bool, AppError>;

    /// Deletes the subscription with its deliveries and attempts. Returns whether it existed.
    async fn delete(&mut self, tenant: TenantId, id: WebhookId) -> Result<bool, AppError>;

    /// The tenant's active subscriptions, for the dispatcher's match.
    async fn active(&mut self, tenant: TenantId) -> Result<Vec<Webhook>, AppError>;
}
