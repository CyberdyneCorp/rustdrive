//! The change feed (owned by W3-FEED). The rules live in
//! `rustdrive_application::usecases::changes`; this file maps HTTP to them and signs feed
//! positions into cursors (`docs/api/changes.md`).

use axum::extract::State;
use rustdrive_api_types::changes::{Change, ChangeList, ListChangesQuery, StartCursor};
use rustdrive_application::ports::page::PageCursor;
use rustdrive_application::usecases::changes::{self as uc, DEFAULT_PAGE_SIZE, ListChanges};
use rustdrive_application::{ErrorCode, RequestContext};
use rustdrive_domain::{DriveId, Event, EventSeq, Timestamp};

use super::prelude::*;

use crate::conventions::{PageTokens, QueryBinding};
use crate::state::AppState;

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
pub(crate) async fn start_cursor(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    tokens: PageTokens,
) -> ApiResult<Json<StartCursor>> {
    let cursors = Cursors::new(&app, tokens);
    let position = uc::start_cursor(&app.services, &ctx).await?;
    Ok(Json(StartCursor {
        cursor: cursors.sign(&ctx, position)?,
    }))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    tokens: PageTokens,
    ApiQuery(query): ApiQuery<ListChangesQuery>,
) -> ApiResult<Json<ChangeList>> {
    let cursors = Cursors::new(&app, tokens);
    let cmd = ListChanges {
        after: cursors.verify(&ctx, &query.cursor)?,
        drive: query.drive_id.map(DriveId::from_uuid),
        limit: query.page_size.unwrap_or(DEFAULT_PAGE_SIZE),
    };
    let page = uc::list_changes(&app.services, &ctx, &cmd).await?;
    Ok(Json(ChangeList {
        changes: page.events.into_iter().map(change_dto).collect(),
        next_cursor: cursors.sign(&ctx, page.next)?,
    }))
}

/// Feed positions as signed page tokens, valid for the event retention window.
///
/// A cursor is bound to the tenant only, not to `driveId`: positions are global, so a client
/// may change its drive filter between calls.
struct Cursors {
    tokens: PageTokens,
    now: Timestamp,
}

impl Cursors {
    fn new(app: &AppState, tokens: PageTokens) -> Self {
        Self {
            tokens: tokens.with_ttl(app.services.settings.event_retention),
            now: app.services.clock.now(),
        }
    }

    fn binding() -> QueryBinding {
        QueryBinding::new("changes")
    }

    fn sign(&self, ctx: &RequestContext, position: EventSeq) -> ApiResult<String> {
        let cursor = PageCursor(position.0.to_string());
        Ok(self
            .tokens
            .sign(ctx.tenant, &Self::binding(), &cursor, self.now)?)
    }

    fn verify(&self, ctx: &RequestContext, token: &str) -> ApiResult<EventSeq> {
        let cursor = self
            .tokens
            .verify(ctx.tenant, &Self::binding(), token, self.now)
            .map_err(|e| match e.code() {
                ErrorCode::CursorExpired => ApiError::new(
                    ErrorCode::CursorExpired,
                    "the cursor is older than the retention window; resync and fetch a new start cursor",
                ),
                _ => e,
            })?;
        cursor
            .0
            .parse()
            .map(EventSeq)
            .map_err(|_| ApiError::new(ErrorCode::InvalidRequest, "the cursor is invalid"))
    }
}

fn change_dto(event: Event) -> Change {
    Change {
        kind: event.kind.as_str().to_owned(),
        file_id: event.node.map(|n| n.as_uuid()),
        drive_id: event.drive.map(|d| d.as_uuid()),
        actor: event.actor.map(|a| a.as_str().to_owned()),
        at: event.at,
        fields: event.payload,
    }
}
