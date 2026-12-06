//! Webhook subscriptions (owned by W2-WEBHOOKS; webhooks spec, decisions C7, C8 and C11 of
//! phase 5). Creating, updating, deleting and replaying need `rustdrive:write` and
//! `drive.webhooks.manage`; reading a subscription and its log needs `rustdrive:read`. Only the
//! owner or a tenant admin sees a subscription: anyone else gets 404. The rules live in
//! `rustdrive_application::usecases::webhooks`; targets are checked by the egress guard the api
//! role installs ([`crate::egress`]).

use axum::extract::State;
use axum::http::HeaderName;
use axum::http::header::CACHE_CONTROL;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::webhooks::{
    self as dto, CreateWebhookRequest, CreatedWebhook, ReplayWebhookQuery, UpdateWebhookRequest,
    Webhook, WebhookDeliveryList, WebhookList,
};
use rustdrive_application::ports::webhook_delivery_repo::DeliveryLogEntry;
use rustdrive_application::usecases::changes::FeedPosition;
use rustdrive_application::usecases::webhooks::manage::{self as uc, NewWebhook, WebhookPatch};
use rustdrive_application::usecases::webhooks::{deliveries, replay};
use rustdrive_application::{AppError, RequestContext};
use rustdrive_domain::{
    self as domain, AttemptStatus, DisabledReason, DriveId, EventKind, EventSeq, NodeId,
    WebhookDelivery as WebhookDeliveryRecord, WebhookId, WebhookStatus,
};

use super::changes::Cursors;
use super::permissions::page_request;
use super::prelude::*;
use crate::auth::ManageWebhooks;
use crate::conventions::{PageTokens, QueryBinding};
use crate::egress::Egress;
use crate::state::AppState;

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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    tokens: PageTokens,
    ApiQuery(query): ApiQuery<PageQuery>,
) -> ApiResult<Json<WebhookList>> {
    let binding = QueryBinding::new("webhooks.list");
    let now = app.services.clock.now();
    let page = page_request(&tokens, &ctx, &binding, query, now)?;
    let webhooks = uc::list_webhooks(&app.services, &ctx, &page).await?;
    Ok(Json(WebhookList {
        next_page_token: webhooks
            .next
            .map(|c| tokens.sign(ctx.tenant, &binding, &c, now))
            .transpose()?,
        webhooks: webhooks.items.into_iter().map(webhook_dto).collect(),
    }))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write, ManageWebhooks>,
    Egress(egress): Egress,
    ApiJson(body): ApiJson<CreateWebhookRequest>,
) -> ApiResult<(
    StatusCode,
    [(HeaderName, &'static str); 1],
    Json<CreatedWebhook>,
)> {
    let cmd = NewWebhook {
        target_url: body.target_url,
        filter: filter(body.filter)?,
    };
    let created = uc::create_webhook(&app.services, &*egress, &ctx, cmd).await?;
    let response = CreatedWebhook {
        webhook: webhook_dto(created.webhook),
        secret: created.secret.expose().to_owned(),
    };
    // The only copy of the secret: no cache may keep it.
    let no_store = [(CACHE_CONTROL, "no-store")];
    Ok((StatusCode::CREATED, no_store, Json(response)))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<Json<Webhook>> {
    let webhook = uc::get_webhook(&app.services, &ctx, WebhookId::from_uuid(id)).await?;
    Ok(Json(webhook_dto(webhook)))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write, ManageWebhooks>,
    Egress(egress): Egress,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(body): ApiJson<UpdateWebhookRequest>,
) -> ApiResult<Json<Webhook>> {
    let patch = WebhookPatch {
        target_url: body.target_url,
        filter: body.filter.map(filter).transpose()?,
        active: body.active,
    };
    let id = WebhookId::from_uuid(id);
    let webhook = uc::update_webhook(&app.services, &*egress, &ctx, id, patch).await?;
    Ok(Json(webhook_dto(webhook)))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write, ManageWebhooks>,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    uc::delete_webhook(&app.services, &ctx, WebhookId::from_uuid(id)).await?;
    Ok(StatusCode::NO_CONTENT)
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    tokens: PageTokens,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<PageQuery>,
) -> ApiResult<Json<WebhookDeliveryList>> {
    let binding = QueryBinding::new("webhooks.deliveries").param("id", &id.to_string());
    let now = app.services.clock.now();
    let page = page_request(&tokens, &ctx, &binding, query, now)?;
    let id = WebhookId::from_uuid(id);
    let log = deliveries::list_deliveries(&app.services, &ctx, id, &page).await?;
    Ok(Json(WebhookDeliveryList {
        next_page_token: log
            .next
            .map(|c| tokens.sign(ctx.tenant, &binding, &c, now))
            .transpose()?,
        deliveries: {
            let cursors = Cursors::new(&app, tokens.clone());
            log.items
                .into_iter()
                .filter_map(|entry| delivery_dto(entry, replay_cursor(&cursors, &ctx, &app)))
                .collect()
        },
    }))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write, ManageWebhooks>,
    tokens: PageTokens,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<ReplayWebhookQuery>,
) -> ApiResult<StatusCode> {
    let id = WebhookId::from_uuid(id);
    // Someone else's or an unknown subscription is 404 whatever the cursor says.
    uc::get_webhook(&app.services, &ctx, id).await?;
    let from = Cursors::new(&app, tokens).verify(&ctx, &query.from)?;
    replay::replay_webhook(&app.services, &ctx, id, from).await?;
    Ok(StatusCode::ACCEPTED)
}

/// The domain filter of a request; an unknown event kind is 400.
fn filter(filter: dto::WebhookFilter) -> Result<domain::WebhookFilter, AppError> {
    let kinds = filter
        .kinds
        .iter()
        .map(|k| {
            EventKind::parse(k)
                .ok_or_else(|| AppError::invalid(format!("{k:?} is not an event kind")))
        })
        .collect::<Result<_, _>>()?;
    Ok(domain::WebhookFilter {
        drives: filter
            .drive_ids
            .into_iter()
            .map(DriveId::from_uuid)
            .collect(),
        folders: filter
            .folder_ids
            .into_iter()
            .map(NodeId::from_uuid)
            .collect(),
        kinds,
        mime_types: filter.mime_types,
    })
}

fn filter_dto(filter: domain::WebhookFilter) -> dto::WebhookFilter {
    dto::WebhookFilter {
        drive_ids: filter.drives.iter().map(DriveId::as_uuid).collect(),
        folder_ids: filter.folders.iter().map(NodeId::as_uuid).collect(),
        kinds: filter.kinds.iter().map(|k| k.as_str().to_owned()).collect(),
        mime_types: filter.mime_types,
    }
}

/// A subscription without its secret.
fn webhook_dto(webhook: domain::Webhook) -> Webhook {
    Webhook {
        id: webhook.id.as_uuid(),
        owner: webhook.owner.as_str().to_owned(),
        target_url: webhook.target_url.as_str().to_owned(),
        filter: filter_dto(webhook.filter),
        status: match webhook.status {
            WebhookStatus::Active => dto::WebhookStatus::Active,
            WebhookStatus::Disabled => dto::WebhookStatus::Disabled,
        },
        disabled_reason: webhook.disabled_reason.map(|r| match r {
            DisabledReason::Owner => dto::WebhookDisabledReason::Owner,
            DisabledReason::DeliveryFailures => dto::WebhookDisabledReason::DeliveryFailures,
        }),
        failing_since: webhook.failing_since,
        created_at: webhook.created_at,
        updated_at: webhook.updated_at,
    }
}

/// One attempt of the log. A delivery whose first attempt is still queued has no line yet:
/// the log lists attempts.
fn delivery_dto(
    entry: DeliveryLogEntry,
    cursor: impl FnOnce(&WebhookDeliveryRecord) -> Option<String>,
) -> Option<dto::WebhookDelivery> {
    let attempt = entry.attempt?;
    let cursor = cursor(&entry.delivery);
    Some(dto::WebhookDelivery {
        webhook_id: entry.delivery.webhook_id,
        kind: entry.delivery.event_kind.as_str().to_owned(),
        file_id: entry.delivery.node.map(|n| n.as_uuid()),
        attempt: attempt.number,
        status: match attempt.status {
            AttemptStatus::Succeeded => dto::WebhookAttemptStatus::Succeeded,
            AttemptStatus::Failed => dto::WebhookAttemptStatus::Failed,
            AttemptStatus::SkippedUnauthorized => dto::WebhookAttemptStatus::SkippedUnauthorized,
            AttemptStatus::BlockedEgress => dto::WebhookAttemptStatus::BlockedEgress,
        },
        response_code: attempt.response_code,
        error: attempt.error_class,
        at: attempt.at,
        cursor,
    })
}

/// A feed cursor just before the delivery's event, so replaying from it delivers that event
/// again; none once the delivery (made just after its event) is past retention. The delivery's
/// creation time stands in for the event's, which it follows by the dispatch delay only.
fn replay_cursor<'a>(
    cursors: &'a Cursors,
    ctx: &'a RequestContext,
    app: &'a AppState,
) -> impl FnOnce(&WebhookDeliveryRecord) -> Option<String> + 'a {
    move |delivery| {
        let retention = i64::try_from(app.services.settings.event_retention.as_secs()).ok()?;
        let expires = delivery
            .created_at
            .unix_timestamp()
            .saturating_add(retention);
        if expires <= app.services.clock.now().unix_timestamp() {
            return None;
        }
        let position = FeedPosition {
            seq: EventSeq(delivery.event_seq.0.saturating_sub(1)),
            at: delivery.created_at,
        };
        cursors.sign(ctx, position).ok()
    }
}
