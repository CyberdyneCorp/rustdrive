//! Webhook subscriptions (`/v1/webhooks`, phase 5): create, read, update, delete, the
//! delivery log and replay. Writes need `rustdrive:write` and `drive.webhooks.manage`.

use reqwest::Method;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::webhooks::{
    CreateWebhookRequest, CreatedWebhook, ReplayWebhookQuery, UpdateWebhookRequest, Webhook,
    WebhookDeliveryList, WebhookList,
};
use uuid::Uuid;

use crate::client::Client;
use crate::error::Result;

const V1: &str = "v1";
const WEBHOOKS: &str = "webhooks";

impl Client {
    /// `GET /v1/webhooks` (`listWebhooks`): the caller's subscriptions, newest first.
    pub async fn list_webhooks(&self, query: &PageQuery) -> Result<WebhookList> {
        let builder = self.request(Method::GET, &[V1, WEBHOOKS]).query(query);
        self.json(builder).await
    }

    /// `POST /v1/webhooks` (`createWebhook`): the signing secret is in this answer only.
    pub async fn create_webhook(&self, request: &CreateWebhookRequest) -> Result<CreatedWebhook> {
        let builder = self.request(Method::POST, &[V1, WEBHOOKS]).json(request);
        self.json(builder).await
    }

    /// `GET /v1/webhooks/{id}` (`getWebhook`).
    pub async fn get_webhook(&self, id: Uuid) -> Result<Webhook> {
        let id = id.to_string();
        let builder = self.request(Method::GET, &[V1, WEBHOOKS, &id]);
        self.json(builder).await
    }

    /// `PATCH /v1/webhooks/{id}` (`updateWebhook`).
    pub async fn update_webhook(
        &self,
        id: Uuid,
        request: &UpdateWebhookRequest,
    ) -> Result<Webhook> {
        let id = id.to_string();
        let builder = self
            .request(Method::PATCH, &[V1, WEBHOOKS, &id])
            .json(request);
        self.json(builder).await
    }

    /// `DELETE /v1/webhooks/{id}` (`deleteWebhook`).
    pub async fn delete_webhook(&self, id: Uuid) -> Result<()> {
        let id = id.to_string();
        let builder = self.request(Method::DELETE, &[V1, WEBHOOKS, &id]);
        self.empty(builder).await.map(drop)
    }

    /// `GET /v1/webhooks/{id}/deliveries` (`listWebhookDeliveries`), newest first.
    pub async fn list_webhook_deliveries(
        &self,
        id: Uuid,
        query: &PageQuery,
    ) -> Result<WebhookDeliveryList> {
        let id = id.to_string();
        let builder = self
            .request(Method::GET, &[V1, WEBHOOKS, &id, "deliveries"])
            .query(query);
        self.json(builder).await
    }

    /// `POST /v1/webhooks/{id}/replay` (`replayWebhook`): answered 202 once queued.
    pub async fn replay_webhook(&self, id: Uuid, query: &ReplayWebhookQuery) -> Result<()> {
        let id = id.to_string();
        let builder = self
            .request(Method::POST, &[V1, WEBHOOKS, &id, "replay"])
            .query(query);
        self.empty(builder).await.map(drop)
    }
}
