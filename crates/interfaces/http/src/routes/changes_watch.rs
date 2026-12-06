//! `GET /v1/changes/watch` (owned by W2-SSE; event-streaming spec, decisions C3 and C4 of
//! phase 5): the change feed as Server-Sent Events. Each message's `id` is a feed cursor and its
//! `data` a `Change`; `Last-Event-ID` (which wins) or `cursor` resumes, neither starts at the
//! end of the feed. Until W2-SSE lands the handler answers 501.
#![allow(
    clippy::unused_async,
    reason = "contract stubs: the bodies land with their wave-2 streams"
)]

use rustdrive_api_types::changes::WatchChangesQuery;
use rustdrive_application::AppError;

use super::prelude::*;

/// Stream changes as they are committed (`text/event-stream`).
#[utoipa::path(
    get,
    path = "/v1/changes/watch",
    tag = "changes",
    operation_id = "watchChanges",
    params(
        WatchChangesQuery,
        ("Last-Event-ID" = Option<String>, Header, description = "The `id` of the last message received; wins over `cursor`"),
    ),
    responses(
        (status = 200, description = "The stream: `retry: 2000`, then one message per change and a `:` comment every `changes.watch_keepalive_seconds`", body = String, content_type = "text/event-stream"),
        (status = 410, description = "The cursor expired; resynchronise", body = Problem, content_type = "application/problem+json"),
        (status = 429, description = "Too many open streams for this principal", body = Problem, content_type = "application/problem+json"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn watch_changes(
    _caller: RequireScope<Read>,
    ApiQuery(_query): ApiQuery<WatchChangesQuery>,
) -> ApiResult<StatusCode> {
    Err(AppError::not_implemented("changes.watch").into())
}
