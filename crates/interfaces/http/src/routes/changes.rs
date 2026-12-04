//! The change feed (owned by W3-FEED).

use rustdrive_api_types::changes::{ChangeList, ListChangesQuery, StartCursor};

use super::prelude::*;

/// A cursor at the current end of the feed; changes after it are returned by `GET /v1/changes`.
#[utoipa::path(
    get,
    path = "/v1/changes/start-cursor",
    tag = "changes",
    operation_id = "startCursor",
    responses(
        (status = 200, description = "The cursor", body = StartCursor),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn start_cursor(_caller: RequireScope<Read>) -> ApiResult<Json<StartCursor>> {
    Err(ApiError::not_implemented("changes.start_cursor"))
}

/// Changes after `cursor` in commit order, limited to drives the caller can read. An expired
/// cursor answers 410 `cursor_expired`.
#[utoipa::path(
    get,
    path = "/v1/changes",
    tag = "changes",
    operation_id = "listChanges",
    params(ListChangesQuery),
    responses(
        (status = 200, description = "Changes and the next cursor", body = ChangeList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn list_changes(
    _caller: RequireScope<Read>,
    ApiQuery(_query): ApiQuery<ListChangesQuery>,
) -> ApiResult<Json<ChangeList>> {
    Err(ApiError::not_implemented("changes.list"))
}
