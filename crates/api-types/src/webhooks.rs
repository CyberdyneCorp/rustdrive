//! Webhook subscriptions (`/v1/webhooks`, phase 5, decisions C7–C11): signed HTTPS
//! deliveries of change-feed events to a tenant's receiver, with a delivery log and replay.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

/// Which events a subscription receives. Every list is optional (absent or empty: no
/// restriction) and holds at most 50 entries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WebhookFilter {
    /// Only events in these drives; a drive the owner cannot read is 404.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drive_ids: Vec<Uuid>,
    /// Only events in these folders' subtrees; a folder the owner cannot read is 404.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folder_ids: Vec<Uuid>,
    /// Only these kinds of the change feed, e.g. `file.created`; another kind is 400.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<String>,
    /// Only files of these MIME types.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mime_types: Vec<String>,
}

/// `POST /v1/webhooks` (`rustdrive:write` and `drive.webhooks.manage`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateWebhookRequest {
    /// An `https` URL of at most 2,048 characters that the egress guard accepts (a private
    /// address or a host outside the tenant allowlist is 422 `egress_blocked`).
    #[schema(example = "https://hooks.example.com/rustdrive")]
    pub target_url: String,
    #[serde(default)]
    pub filter: WebhookFilter,
}

/// `PATCH /v1/webhooks/{id}`: only the fields present change.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpdateWebhookRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<WebhookFilter>,
    /// `false` disables the subscription (`disabledReason: owner`); `true` re-enables it and
    /// clears its failure window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<bool>,
}

/// `active` or `disabled`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WebhookStatus {
    Active,
    Disabled,
}

/// Why a subscription is disabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WebhookDisabledReason {
    /// Its owner or a tenant admin disabled it.
    Owner,
    /// Every delivery failed for `webhooks.failure_window_hours`.
    DeliveryFailures,
}

/// A subscription; its secret is never returned after creation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Webhook {
    pub id: Uuid,
    /// Subject of the owner, whose access every delivery is checked against.
    pub owner: String,
    pub target_url: String,
    pub filter: WebhookFilter,
    pub status: WebhookStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled_reason: Option<WebhookDisabledReason>,
    /// Since when every delivery has failed, if one has.
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub failing_since: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// `POST /v1/webhooks`: the subscription and its signing secret, shown this once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreatedWebhook {
    #[serde(flatten)]
    pub webhook: Webhook,
    /// `whsec_` and the base64 of 32 random bytes (Standard Webhooks).
    #[schema(example = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw")]
    pub secret: String,
}

/// `GET /v1/webhooks`: the caller's subscriptions (a tenant admin's: every one), newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WebhookList {
    pub webhooks: Vec<Webhook>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

/// How one delivery attempt ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WebhookAttemptStatus {
    Succeeded,
    Failed,
    /// The owner could not read the event's node, or lost `drive.webhooks.manage`: nothing
    /// was sent.
    SkippedUnauthorized,
    /// The egress guard refused the target: nothing was sent.
    BlockedEgress,
}

/// One entry of the delivery log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WebhookDelivery {
    /// The `webhook-id` header: the same for every attempt and replay of one event.
    pub webhook_id: String,
    /// Event kind, e.g. `file.created`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_id: Option<Uuid>,
    /// 1 for the first attempt.
    pub attempt: u32,
    pub status: WebhookAttemptStatus,
    /// The receiver's HTTP status, when it answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_code: Option<u16>,
    /// The failure class (`timeout`, `network`, `too_large`, `redirect`, a blocked class),
    /// never a resolved address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// A change-feed cursor just before this entry's event: replaying from it delivers this
    /// event and every later matching one again. Absent once the event left retention.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// `GET /v1/webhooks/{id}/deliveries`, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WebhookDeliveryList {
    pub deliveries: Vec<WebhookDelivery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

/// `POST /v1/webhooks/{id}/replay`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct ReplayWebhookQuery {
    /// A change-feed cursor: every matching event after it is delivered again (an expired
    /// cursor is 410 `cursor_expired`).
    pub from: String,
}
