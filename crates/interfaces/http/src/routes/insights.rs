//! `/v1/files/{fileId}/insights` (change `ai-metadata-pipeline`, AI11 and AI18): asking for a
//! file's insights, reading and deleting them. The rules live in
//! `rustdrive_application::usecases::ai`.
//!
//! - **200**: the insights, as JSON strings: untrusted text that a client shows as plain text.
//! - **202** with `Retry-After`: being made, or waiting for the model service; `state` says which.
//! - **404 `no_insights`**: none; `reason` says why when an attempt made none.
//!
//! Every answer, errors included, is `private, no-store` ([`private`]), and a request for
//! insights is never kept for `Idempotency-Key` (`conventions::idempotency`).

use axum::http::HeaderValue;
use axum::http::header::{CACHE_CONTROL, RETRY_AFTER};
use axum::response::{IntoResponse, Response};

use rustdrive_api_types::insights::{Insights, InsightsPending, InsightsProgress};
use rustdrive_application::AppError;
use rustdrive_application::usecases::ai::{self as uc, InsightsAnswer, InsightsView};
use rustdrive_domain::{InsightReason, NodeId, Timestamp};

use super::labels::label_dto;
use super::prelude::*;

/// Seconds a client waits before asking again for insights being made: a request to the model
/// takes seconds.
const MAKING_RETRY: HeaderValue = HeaderValue::from_static("2");
/// The same while the file waits for the model service: `ai.sweep` looks every minute.
const WAITING_RETRY: HeaderValue = HeaderValue::from_static("60");

/// Marks every answer of the insights routes as nobody's to keep.
pub(crate) async fn private(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    response
}

/// Get a file's AI insights: a summary, the text found in a picture, and suggested labels.
///
/// Needs read access, like a download: 404 without it, 410 `content_destroyed` after a shred.
/// Reading asks for nothing: 404 `no_insights` until somebody with write access does, with a
/// `reason` when an attempt made none, and below a confidential folder. 202 while they are
/// made. 404 `ai_off` while the operator or the organization has the feature off.
///
/// The text was written by a model that read the file, and a file can make it write anything:
/// show it as plain text and say that an AI wrote it.
#[utoipa::path(
    get,
    path = "/v1/files/{fileId}/insights",
    tag = "files",
    operation_id = "getFileInsights",
    params(("fileId" = Uuid, Path)),
    responses(
        (status = 200, description = "The insights", body = Insights),
        (status = 202, description = "Not ready: ask again after `Retry-After` seconds", body = InsightsPending,
            headers(("Retry-After" = u32, description = "Seconds to wait"))),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn get_insights(
    RequireScope { ctx, services, .. }: RequireScope<Read>,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<Response> {
    let answer = uc::read_insights(&services, &ctx, NodeId::from_uuid(id)).await?;
    respond(answer, services.clock.now())
}

/// Ask for a file's AI insights.
///
/// This sends the file's content to the provider the organization consented to. Needs write
/// access. 202 queues it (one job per content, however many people ask); 200 when the insights
/// exist already, and nothing is sent. No body is needed.
///
/// 409 `ai_not_allowed` below a confidential folder or for an unsupported type (`canDescribe`
/// is false), 409 `conflict` in the trash, 429 `rate_limited` past 20 files a minute, 429
/// `ai_limit` past the organization's files of the day, 404 `ai_off` while the operator or the
/// organization has the feature off. `Idempotency-Key` has no effect: asking twice is safe.
#[utoipa::path(
    post,
    path = "/v1/files/{fileId}/insights",
    tag = "files",
    operation_id = "requestFileInsights",
    params(("fileId" = Uuid, Path)),
    responses(
        (status = 200, description = "They exist already", body = Insights),
        (status = 202, description = "Queued: ask again after `Retry-After` seconds", body = InsightsPending,
            headers(("Retry-After" = u32, description = "Seconds to wait"))),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn request_insights(
    RequireScope { ctx, services, .. }: RequireScope<Write>,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<Response> {
    let answer = uc::request_insights(&services, &ctx, NodeId::from_uuid(id)).await?;
    respond(answer, services.clock.now())
}

/// Delete a file's AI insights.
///
/// Needs write access. They belong to the content, so every file with the same content loses
/// them; labels that people attached stay. 409 `conflict` while they are queued or being made,
/// and nothing is deleted: the job could bring them back. A file that waits for the model
/// service is no longer sent. 404 `no_insights` when there are none.
#[utoipa::path(
    delete,
    path = "/v1/files/{fileId}/insights",
    tag = "files",
    operation_id = "deleteFileInsights",
    params(("fileId" = Uuid, Path)),
    responses(
        (status = 204, description = "Deleted"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn delete_insights(
    RequireScope { ctx, services, .. }: RequireScope<Write>,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    uc::delete_insights(&services, &ctx, NodeId::from_uuid(id)).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn respond(answer: InsightsAnswer, now: Timestamp) -> ApiResult<Response> {
    match answer {
        InsightsAnswer::Ready(view) => Ok(Json(insights_dto(*view)).into_response()),
        InsightsAnswer::Pending => Ok(pending(InsightsProgress::Making, MAKING_RETRY)),
        InsightsAnswer::Waiting => Ok(pending(InsightsProgress::Waiting, WAITING_RETRY)),
        InsightsAnswer::NotMade { reason, retry_at } => Err(not_made(reason, retry_at, now).into()),
    }
}

fn pending(state: InsightsProgress, retry: HeaderValue) -> Response {
    let body = Json(InsightsPending { state });
    (StatusCode::ACCEPTED, [(RETRY_AFTER, retry)], body).into_response()
}

/// 404: an attempt made none. `Retry-After` when asking again before then changes nothing.
fn not_made(reason: InsightReason, retry_at: Option<Timestamp>, now: Timestamp) -> AppError {
    let err = AppError::no_insights_for(reason);
    match retry_at {
        Some(at) if at > now => err.with_retry_after((at - now).unsigned_abs()),
        _ => err,
    }
}

fn insights_dto(view: InsightsView) -> Insights {
    Insights {
        file_id: view.node.as_uuid(),
        version_id: view.version.as_uuid(),
        summary: view.summary,
        language: view.language,
        text: view.text,
        suggested_labels: view.labels.into_iter().map(label_dto).collect(),
        truncated: view.truncated,
        outdated: view.outdated,
        models: view.models,
        provider: view.provider,
        made_at: view.made_at,
    }
}
