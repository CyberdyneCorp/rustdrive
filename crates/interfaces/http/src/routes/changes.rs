//! The change feed (owned by W3-FEED). The rules live in
//! `rustdrive_application::usecases::changes`; this file maps HTTP to them and signs feed
//! positions into cursors (`docs/api/changes.md`).

use std::time::Duration;

use axum::extract::State;
use rustdrive_api_types::changes::{Change, ChangeList, ListChangesQuery, StartCursor};
use rustdrive_application::ports::page::PageCursor;
use rustdrive_application::usecases::changes::{
    self as uc, DEFAULT_PAGE_SIZE, FeedPosition, ListChanges,
};
use rustdrive_application::{ErrorCode, RequestContext, consistency};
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
    // Listings read after it must not miss what the cursor already skips (phase 7, S7).
    consistency::note_primary_read();
    Ok(Json(StartCursor {
        cursor: cursors.sign(&ctx, position)?,
    }))
}

/// Changes after `cursor` in commit order, limited to what the caller can read now. A page can
/// be short, even empty, while more changes wait: only `upToDate` says the feed is caught up.
/// An expired cursor answers 410 `cursor_expired`.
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
        kinds: None,
    };
    let page = uc::list_changes(&app.services, &ctx, &cmd).await?;
    // A client reloads its listings on these changes: the reload must see them (phase 7, S7).
    consistency::note_primary_read();
    Ok(Json(ChangeList {
        changes: page.events.into_iter().map(change_dto).collect(),
        next_cursor: cursors.sign(&ctx, page.next)?,
        up_to_date: page.up_to_date,
    }))
}

/// Feed positions as signed page tokens: `"{seq}:{at}"`, with `at` the position's time in Unix
/// seconds.
///
/// A cursor expires `retention` after its position's time, not after it was signed: re-signing
/// an old backlog position must not give it a fresh lease past the purge. `verify` also checks
/// `at` against the retention in force now, so lowering `changes.retention_days` expires
/// cursors signed under the longer window.
///
/// A cursor is bound to the tenant only, not to `driveId`: positions are global, so a client
/// may change its drive filter between calls.
pub(super) struct Cursors {
    tokens: PageTokens,
    retention: Duration,
    now: Timestamp,
}

impl Cursors {
    pub(super) fn new(app: &AppState, tokens: PageTokens) -> Self {
        let retention = app.services.settings.event_retention;
        Self {
            tokens: tokens.with_ttl(retention),
            retention,
            now: app.services.clock.now(),
        }
    }

    fn binding() -> QueryBinding {
        QueryBinding::new("changes")
    }

    pub(super) fn sign(&self, ctx: &RequestContext, position: FeedPosition) -> ApiResult<String> {
        let at = position.at.min(self.now);
        let cursor = PageCursor(format!("{}:{}", position.seq.0, at.unix_timestamp()));
        Ok(self
            .tokens
            .sign(ctx.tenant, &Self::binding(), &cursor, at)?)
    }

    pub(super) fn verify(&self, ctx: &RequestContext, token: &str) -> ApiResult<EventSeq> {
        let cursor = self
            .tokens
            .verify(ctx.tenant, &Self::binding(), token, self.now)
            .map_err(|e| match e.code() {
                ErrorCode::CursorExpired => expired(),
                _ => e,
            })?;
        let (seq, at) = parse_cursor(&cursor.0)
            .ok_or_else(|| ApiError::new(ErrorCode::InvalidRequest, "the cursor is invalid"))?;
        let retention = i64::try_from(self.retention.as_secs()).unwrap_or(i64::MAX);
        if at.saturating_add(retention) <= self.now.unix_timestamp() {
            return Err(expired());
        }
        Ok(seq)
    }
}

/// `"{seq}:{at}"` as signed by [`Cursors::sign`].
fn parse_cursor(cursor: &str) -> Option<(EventSeq, i64)> {
    let (seq, at) = cursor.split_once(':')?;
    Some((EventSeq(seq.parse().ok()?), at.parse().ok()?))
}

fn expired() -> ApiError {
    ApiError::new(
        ErrorCode::CursorExpired,
        "the cursor is older than the retention window; resync and fetch a new start cursor",
    )
}

pub(super) fn change_dto(event: Event) -> Change {
    Change {
        kind: event.kind.as_str().to_owned(),
        file_id: event.node.map(|n| n.as_uuid()),
        drive_id: event.drive.map(|d| d.as_uuid()),
        actor: event.actor.map(|a| a.as_str().to_owned()),
        at: event.at,
        fields: event.payload,
    }
}
