//! `GET /v1/changes/watch` (owned by W2-SSE; event-streaming spec, decisions C3 and C4 of
//! phase 5): the change feed as Server-Sent Events. Each message's `id` is a feed cursor and its
//! `data` a `Change`; a message with an `id` and no `data` moves the resume point past changes
//! the caller may not see. `Last-Event-ID` (which wins) or `cursor` resumes, neither starts at the
//! end of the feed. The rules live in
//! `rustdrive_application::usecases::changes::watch`; this file checks the request, opens the
//! stream on the node's `WatchHub` and writes its messages (`docs/api/changes.md`).

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::Extension;
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderMap, HeaderName, HeaderValue};
use axum::response::sse::{Event as Message, Sse};
use axum::response::{IntoResponse, Response};
use futures::stream::BoxStream;
use futures::{Stream, StreamExt};
use rustdrive_api_types::changes::WatchChangesQuery;
use rustdrive_application::ports::WalPositions;
use rustdrive_application::tenancy::TenantServices;
use rustdrive_application::usecases::changes::FeedPosition;
use rustdrive_application::usecases::changes::watch::{WatchItem, WatchRequest, WatchStream};
use rustdrive_application::{AppError, RequestContext, WalPosition};
use rustdrive_domain::{DriveId, Event, EventKind, FeedVisibility};

use super::changes::{Cursors, change_dto};
use super::prelude::*;
use crate::consistency::{self, Positions};
use crate::conventions::PageTokens;
use crate::watch::ShardHubs;

/// The SSE `retry` field: how long a client waits before reconnecting.
const RETRY: Duration = Duration::from_millis(2000);
/// Tells nginx-style proxies not to buffer the stream.
const X_ACCEL_BUFFERING: HeaderName = HeaderName::from_static("x-accel-buffering");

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
        (status = 400, description = "An unknown or hidden kind in `kinds`, or a tampered or foreign cursor", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "The caller cannot read the `driveId` drive", body = Problem, content_type = "application/problem+json"),
        (status = 410, description = "The cursor expired; resynchronise", body = Problem, content_type = "application/problem+json"),
        (status = 429, description = "Too many open streams for this principal", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "This node does not serve the change stream, or is shutting down", body = Problem, content_type = "application/problem+json"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn watch_changes(
    RequireScope { ctx, services, .. }: RequireScope<Read>,
    hubs: Option<Extension<ShardHubs>>,
    positions: Option<Extension<Positions>>,
    tokens: PageTokens,
    headers: HeaderMap,
    ApiQuery(query): ApiQuery<WatchChangesQuery>,
) -> ApiResult<Response> {
    // The hub of the tenant's shard (phase 8, T12).
    let Some(Extension(hubs)) = hubs else {
        return Err(AppError::unavailable("this node does not serve the change stream").into());
    };
    let Some(hub) = hubs.hub(services.shard()) else {
        return Err(AppError::shard_unavailable().into());
    };
    let kinds = query.kinds.as_deref().map(parse_kinds).transpose()?;
    let cursor = last_event_id(&headers)?.or(query.cursor);
    let after = match cursor {
        Some(cursor) => Some(Cursors::new(&services, tokens.clone()).verify(&ctx, &cursor)?),
        None => None,
    };
    let request = WatchRequest {
        after,
        drive: query.drive_id.map(DriveId::from_uuid),
        kinds,
    };
    // Ends at the tenant's cut-over to another shard; the client resumes there. Listening
    // starts before the stream opens, so a cut-over meanwhile is not missed (one before this
    // point is caught by the old shard's tenant gate at the stream's next read).
    let relocation = hubs.relocation(ctx.tenant, services.shard().clone());
    let stream = hub.open(services.shared(), ctx.clone(), request).await?;
    let stream = relocation.ends(stream);
    let headers = [
        (CACHE_CONTROL, HeaderValue::from_static("no-store")),
        (X_ACCEL_BUFFERING, HeaderValue::from_static("no")),
    ];
    let positions = positions.map(|Extension(Positions(p))| p);
    Ok((
        headers,
        Sse::new(crate::watch::counted(messages(
            stream,
            Signer {
                services,
                tokens,
                ctx,
            },
            positions,
        ))),
    )
        .into_response())
}

/// `Last-Event-ID`, which a reconnecting `EventSource` sends; blank counts as absent.
fn last_event_id(headers: &HeaderMap) -> ApiResult<Option<String>> {
    let Some(value) = headers.get("last-event-id") else {
        return Ok(None);
    };
    let value = value
        .to_str()
        .map_err(|_| ApiError::from(AppError::invalid("Last-Event-ID is not a cursor")))?;
    Ok(Some(value.trim())
        .filter(|v| !v.is_empty())
        .map(str::to_owned))
}

/// `kinds=a,b`: kinds of the change feed. An unknown kind, or one the feed never shows, is 400.
fn parse_kinds(list: &str) -> ApiResult<BTreeSet<EventKind>> {
    list.split(',')
        .map(str::trim)
        .map(|name| match EventKind::parse(name) {
            Some(kind) if kind.feed_visibility() != FeedVisibility::Hidden => Ok(kind),
            _ => Err(AppError::invalid(format!("`{name}` is not a change-feed kind")).into()),
        })
        .collect()
}

/// Signs each message's position into a feed cursor, at the time it is sent.
struct Signer {
    services: TenantServices,
    tokens: PageTokens,
    ctx: RequestContext,
}

impl Signer {
    fn cursor(&self, position: FeedPosition) -> Option<String> {
        Cursors::new(&self.services, self.tokens.clone())
            .sign(&self.ctx, position)
            .map_err(|err| tracing::warn!(error = ?err, "change stream: cannot sign a cursor"))
            .ok()
    }

    fn message(&self, event: Event) -> Option<Message> {
        let position = FeedPosition {
            seq: event.seq,
            at: event.at,
        };
        Message::default()
            .id(self.cursor(position)?)
            .json_data(change_dto(event))
            .map_err(|err| tracing::warn!(error = %err, "change stream: cannot encode a change"))
            .ok()
    }

    /// A message with only an `id`: `EventSource` keeps it as `lastEventId` without firing an event.
    fn checkpoint(&self, position: FeedPosition) -> Option<Message> {
        Some(Message::default().id(self.cursor(position)?))
    }
}

/// `retry`, then one message per change or checkpoint and a comment per keep-alive. The stream ends with the
/// watch stream, or at its first error, which is logged: the status line is long gone, so the
/// client learns of it by reconnecting.
fn messages(
    stream: WatchStream,
    signer: Signer,
    positions: Option<Arc<dyn WalPositions>>,
) -> impl Stream<Item = Result<Message, Infallible>> {
    let retry = futures::stream::iter([Message::default().retry(RETRY)]);
    let rest = with_tokens(stream, positions).scan(signer, |signer, item| {
        let message = match item {
            Outgoing::Token(position) => {
                Some(Message::default().comment(consistency::comment(position)))
            }
            Outgoing::Item(Ok(WatchItem::Change(event))) => signer.message(event),
            Outgoing::Item(Ok(WatchItem::KeepAlive)) => Some(Message::default().comment("")),
            Outgoing::Item(Ok(WatchItem::Checkpoint(position))) => signer.checkpoint(position),
            Outgoing::Item(Err(err)) => {
                tracing::info!(code = ?err.code(), "change stream ended by a failed read");
                None
            }
        };
        futures::future::ready(message)
    });
    retry.chain(rest).map(Ok)
}

/// Most items of the watch stream that share one consistency token.
const TOKEN_BATCH: usize = 64;

/// An item of the watch stream, or the consistency token sent before a batch of them.
enum Outgoing {
    Token(WalPosition),
    Item(Result<WatchItem, AppError>),
}

/// With a read replica (phase 7, S7), puts the primary's position before each batch of items
/// that holds a change: a client reloading a listing on a change then reads at least that far.
/// The position is read after the batch's changes were, so it is past their commits. A batch is
/// what the stream has ready, so nothing waits for a token. Without a replica, no tokens.
fn with_tokens(
    stream: WatchStream,
    positions: Option<Arc<dyn WalPositions>>,
) -> BoxStream<'static, Outgoing> {
    let Some(positions) = positions else {
        return stream.map(Outgoing::Item).boxed();
    };
    stream
        .ready_chunks(TOKEN_BATCH)
        .then(move |items| {
            let positions = Arc::clone(&positions);
            async move {
                let changes = items.iter().any(|i| matches!(i, Ok(WatchItem::Change(_))));
                let token = if changes {
                    positions
                        .current()
                        .await
                        .map_err(|err| tracing::warn!(error = %err, "change stream: no token"))
                        .ok()
                } else {
                    None
                };
                let items = items.into_iter().map(Outgoing::Item);
                futures::stream::iter(token.map(Outgoing::Token).into_iter().chain(items))
            }
        })
        .flatten()
        .boxed()
}
