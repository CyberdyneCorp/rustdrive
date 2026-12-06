//! `get_changes`: the change feed by cursor polling (decision C8; live watch arrives in phase
//! 5). Only changes to what the caller can read now are returned, as for `GET /v1/changes`.
//!
//! The cursor is a signed page token of `"{seq}:{at}"`, bound to the tenant only (positions
//! are global, so the drive filter may change between calls), exactly as the REST feed's. It
//! expires when its position leaves the retention window (`at` + `changes.retention_days`), or
//! when the page token itself expires, whichever comes first: an agent that comes back after
//! either gets `cursor_expired` and starts again without a cursor. Without a cursor the feed is
//! read from its current end.

use std::time::Duration;

use rustdrive_api_types::changes::Change;
use rustdrive_application::ports::page::PageCursor;
use rustdrive_application::usecases::changes::{
    self as uc, DEFAULT_PAGE_SIZE, FeedPosition, ListChanges,
};
use rustdrive_application::{AppError, ErrorCode, RequestContext};
use rustdrive_domain::{DriveId, Event, EventSeq, Timestamp};
use serde::Serialize;

use super::{ToolResult, app_error, to_value};
use crate::McpState;
use crate::inputs::GetChangesInput;

/// The listing a feed cursor is bound to.
const OPERATION: &str = "mcp.get_changes";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ChangePage {
    changes: Vec<Change>,
    /// Resume from here; always present.
    next_cursor: String,
    /// Nothing is left: poll again later. Otherwise call again at once, even after a short or
    /// empty page.
    up_to_date: bool,
}

pub(super) async fn run(
    state: &McpState,
    ctx: &RequestContext,
    input: GetChangesInput,
) -> ToolResult {
    let cursors = Cursors::new(state);
    let after = match input.cursor.as_deref() {
        Some(token) => cursors.verify(ctx, token),
        None => uc::start_cursor(&state.services, ctx).await.map(|p| p.seq),
    }
    .map_err(|e| app_error(&e))?;
    let cmd = ListChanges {
        after,
        drive: input.drive_id.map(DriveId::from_uuid),
        limit: input.page_size.unwrap_or(DEFAULT_PAGE_SIZE),
        kinds: None,
    };
    let page = uc::list_changes(&state.services, ctx, &cmd)
        .await
        .map_err(|e| app_error(&e))?;
    to_value(&ChangePage {
        changes: page.events.into_iter().map(change).collect(),
        next_cursor: cursors.sign(ctx, page.next).map_err(|e| app_error(&e))?,
        up_to_date: page.up_to_date,
    })
}

/// Feed positions as signed page tokens.
struct Cursors<'a> {
    state: &'a McpState,
    retention: Duration,
    now: Timestamp,
}

impl<'a> Cursors<'a> {
    fn new(state: &'a McpState) -> Self {
        Self {
            state,
            retention: state.services.settings.event_retention,
            now: state.services.clock.now(),
        }
    }

    fn sign(&self, ctx: &RequestContext, position: FeedPosition) -> Result<String, AppError> {
        let at = position.at.min(self.now);
        let cursor = PageCursor(format!("{}:{}", position.seq.0, at.unix_timestamp()));
        let tokens = &self.state.page_tokens;
        tokens.sign(ctx.tenant, OPERATION, &[], &cursor, self.now)
    }

    fn verify(&self, ctx: &RequestContext, token: &str) -> Result<EventSeq, AppError> {
        let tokens = &self.state.page_tokens;
        let cursor = tokens
            .verify(ctx.tenant, OPERATION, &[], token, self.now)
            .map_err(|e| {
                if e.is(ErrorCode::CursorExpired) {
                    expired()
                } else {
                    e
                }
            })?;
        let (seq, at) =
            parse_cursor(&cursor.0).ok_or_else(|| AppError::invalid("the cursor is invalid"))?;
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

fn expired() -> AppError {
    AppError::new(
        ErrorCode::CursorExpired,
        "the cursor has expired; call again without a cursor to resume at the feed's end",
    )
}

fn change(event: Event) -> Change {
    Change {
        kind: event.kind.as_str().to_owned(),
        file_id: event.node.map(|n| n.as_uuid()),
        drive_id: event.drive.map(|d| d.as_uuid()),
        actor: event.actor.map(|a| a.as_str().to_owned()),
        at: event.at,
        fields: event.payload,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursors_parse_only_their_own_shape() {
        assert_eq!(
            parse_cursor("42:1700000000"),
            Some((EventSeq(42), 1_700_000_000))
        );
        assert_eq!(parse_cursor("42"), None);
        assert_eq!(parse_cursor("x:1"), None);
    }
}
