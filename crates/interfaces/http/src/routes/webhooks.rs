//! Webhook subscriptions (owned by W2-WEBHOOKS; webhooks spec, decisions C7, C8 and C11 of
//! phase 5). Creating, updating, deleting and replaying need `rustdrive:write` and
//! `drive.webhooks.manage`; reading a subscription and its log needs `rustdrive:read`. Only the
//! owner or a tenant admin sees a subscription: anyone else gets 404. Until W2-WEBHOOKS lands
//! the handlers answer 501.
#![allow(
    clippy::unused_async,
    reason = "contract stubs: the bodies land with their wave-2 streams"
)]

use rustdrive_api_types::PageQuery;
use rustdrive_api_types::webhooks::{
    CreateWebhookRequest, CreatedWebhook, ReplayWebhookQuery, UpdateWebhookRequest, Webhook,
    WebhookDeliveryList, WebhookList,
};
use rustdrive_application::AppError;

use super::prelude::*;
use crate::auth::ManageWebhooks;

/// The caller's subscriptions (a tenant admin's: every one), newest first.
#[utoipa::path(
    get,
    path = "/v1/webhooks",
    tag = "webhooks",
    operation_id = "listWebhooks",
    params(PageQuery),
    responses(
        (status = 200, description = "One page of subscriptions", body = WebhookList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn list_webhooks(
    _caller: RequireScope<Read>,
    ApiQuery(_query): ApiQuery<PageQuery>,
) -> ApiResult<Json<WebhookList>> {
    Err(AppError::not_implemented("webhooks.list").into())
}

/// Subscribe a receiver; the signing secret is in this answer only.
#[utoipa::path(
    post,
    path = "/v1/webhooks",
    tag = "webhooks",
    operation_id = "createWebhook",
    request_body = CreateWebhookRequest,
    responses(
        (status = 201, description = "The subscription and its secret", body = CreatedWebhook),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn create_webhook(
    _caller: RequireScope<Write, ManageWebhooks>,
    ApiJson(_body): ApiJson<CreateWebhookRequest>,
) -> ApiResult<(StatusCode, Json<CreatedWebhook>)> {
    Err(AppError::not_implemented("webhooks.create").into())
}

/// One subscription, without its secret.
#[utoipa::path(
    get,
    path = "/v1/webhooks/{id}",
    tag = "webhooks",
    operation_id = "getWebhook",
    params(("id" = Uuid, Path, description = "The subscription's ID")),
    responses(
        (status = 200, description = "The subscription", body = Webhook),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn get_webhook(
    _caller: RequireScope<Read>,
    ApiPath(_id): ApiPath<Uuid>,
) -> ApiResult<Json<Webhook>> {
    Err(AppError::not_implemented("webhooks.get").into())
}

/// Change the target, the filter, or disable and re-enable a subscription.
#[utoipa::path(
    patch,
    path = "/v1/webhooks/{id}",
    tag = "webhooks",
    operation_id = "updateWebhook",
    params(("id" = Uuid, Path, description = "The subscription's ID")),
    request_body = UpdateWebhookRequest,
    responses(
        (status = 200, description = "The updated subscription", body = Webhook),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn update_webhook(
    _caller: RequireScope<Write, ManageWebhooks>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiJson(_body): ApiJson<UpdateWebhookRequest>,
) -> ApiResult<Json<Webhook>> {
    Err(AppError::not_implemented("webhooks.update").into())
}

/// Delete a subscription and its delivery log.
#[utoipa::path(
    delete,
    path = "/v1/webhooks/{id}",
    tag = "webhooks",
    operation_id = "deleteWebhook",
    params(("id" = Uuid, Path, description = "The subscription's ID")),
    responses(
        (status = 204, description = "Deleted"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn delete_webhook(
    _caller: RequireScope<Write, ManageWebhooks>,
    ApiPath(_id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    Err(AppError::not_implemented("webhooks.delete").into())
}

/// The subscription's delivery attempts, newest first.
#[utoipa::path(
    get,
    path = "/v1/webhooks/{id}/deliveries",
    tag = "webhooks",
    operation_id = "listWebhookDeliveries",
    params(("id" = Uuid, Path, description = "The subscription's ID"), PageQuery),
    responses(
        (status = 200, description = "One page of attempts", body = WebhookDeliveryList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn list_webhook_deliveries(
    _caller: RequireScope<Read>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiQuery(_query): ApiQuery<PageQuery>,
) -> ApiResult<Json<WebhookDeliveryList>> {
    Err(AppError::not_implemented("webhooks.deliveries").into())
}

/// Deliver every matching event after a feed cursor again, still within retention.
#[utoipa::path(
    post,
    path = "/v1/webhooks/{id}/replay",
    tag = "webhooks",
    operation_id = "replayWebhook",
    params(("id" = Uuid, Path, description = "The subscription's ID"), ReplayWebhookQuery),
    responses(
        (status = 202, description = "The replay is queued"),
        (status = 410, description = "The cursor expired", body = Problem, content_type = "application/problem+json"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn replay_webhook(
    _caller: RequireScope<Write, ManageWebhooks>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiQuery(_query): ApiQuery<ReplayWebhookQuery>,
) -> ApiResult<StatusCode> {
    Err(AppError::not_implemented("webhooks.replay").into())
}
