use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{SubjectId, TenantId, Webhook, WebhookId, WebhookStatus};

use super::{FakeTx, paginate};
use crate::error::AppError;
use crate::ports::WebhookRepo;
use crate::ports::page::{Page, PageRequest};

#[derive(Debug, Clone, Default)]
pub struct WebhookTable {
    pub subscriptions: BTreeMap<(TenantId, WebhookId), Webhook>,
}

#[async_trait]
impl WebhookRepo for FakeTx {
    async fn insert(&mut self, webhook: &Webhook) -> Result<(), AppError> {
        let table = &mut self.state().webhooks.subscriptions;
        table.insert((webhook.tenant, webhook.id), webhook.clone());
        Ok(())
    }

    async fn get(&mut self, tenant: TenantId, id: WebhookId) -> Result<Option<Webhook>, AppError> {
        Ok(self
            .state()
            .webhooks
            .subscriptions
            .get(&(tenant, id))
            .cloned())
    }

    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: WebhookId,
    ) -> Result<Option<Webhook>, AppError> {
        WebhookRepo::get(self, tenant, id).await
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        owner: Option<&SubjectId>,
        page: &PageRequest,
    ) -> Result<Page<Webhook>, AppError> {
        let mut items: Vec<Webhook> = self
            .state()
            .webhooks
            .subscriptions
            .values()
            .filter(|w| w.tenant == tenant && owner.is_none_or(|o| &w.owner == o))
            .cloned()
            .collect();
        items.sort_by_key(|w| std::cmp::Reverse((w.created_at, w.id)));
        Ok(paginate(items, page))
    }

    async fn update(&mut self, webhook: &Webhook) -> Result<bool, AppError> {
        let table = &mut self.state().webhooks.subscriptions;
        match table.get_mut(&(webhook.tenant, webhook.id)) {
            Some(row) => {
                *row = webhook.clone();
                Ok(true)
            }
            None => Ok(false),
        }
    }

    async fn delete(&mut self, tenant: TenantId, id: WebhookId) -> Result<bool, AppError> {
        let state = self.state();
        let existed = state.webhooks.subscriptions.remove(&(tenant, id)).is_some();
        state.webhook_deliveries.remove_subscription(tenant, id);
        Ok(existed)
    }

    async fn active(&mut self, tenant: TenantId) -> Result<Vec<Webhook>, AppError> {
        Ok(self
            .state()
            .webhooks
            .subscriptions
            .values()
            .filter(|w| w.tenant == tenant && w.status == WebhookStatus::Active)
            .cloned()
            .collect())
    }
}
