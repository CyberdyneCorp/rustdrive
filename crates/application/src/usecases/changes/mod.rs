//! Change feed: start cursor and change listing in commit order, with read-time authorization
//! and retention (tasks 9.3, 9.4; `docs/api/changes.md`).
//!
//! - **Positions** are event sequence numbers. Listings stop at the safe watermark
//!   ([`EventReader::safe_watermark`](crate::ports::EventReader::safe_watermark)), so an event
//!   that commits late is never skipped: a position is only handed out once every lower
//!   number is final. The HTTP layer signs positions into opaque cursors that expire with the
//!   retention window (410 `cursor_expired`).
//! - **Read-time authorization**: only events of drives the caller can read *now* are
//!   returned; kinds hidden from the feed (denials, keys, admin actions; decision A5) never
//!   are, and actor-only kinds (stars) only to their actor.
//! - **Retention**: [`purge::EventPurge`] deletes events past the window.

pub mod purge;

use rustdrive_domain::{Access, DriveId, Event, EventSeq};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::event_reader::EventQuery;
use crate::usecases::Services;
use crate::usecases::access::authorize_drive;

/// Changes per page when the client does not say.
pub const DEFAULT_PAGE_SIZE: u16 = 100;
/// Largest page.
pub const MAX_PAGE_SIZE: u16 = 1000;

/// `GET /v1/changes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListChanges {
    /// Changes after this position.
    pub after: EventSeq,
    /// Only this drive; the caller must be able to read it (404 otherwise).
    pub drive: Option<DriveId>,
    /// Clamped to `1..=MAX_PAGE_SIZE`.
    pub limit: u16,
}

/// One page of the feed.
#[derive(Debug, Clone, PartialEq)]
pub struct ChangePage {
    /// In commit order.
    pub events: Vec<Event>,
    /// Where the next listing resumes. A full page (`limit` events) means more may follow at
    /// once; a shorter one means the caller is up to date.
    pub next: EventSeq,
}

/// The current end of the feed: listing from here returns only later changes.
pub async fn start_cursor(s: &Services, _ctx: &RequestContext) -> Result<EventSeq, AppError> {
    let mut tx = s.uow.begin().await?;
    let watermark = tx.event_reader().safe_watermark().await?;
    tx.commit().await?;
    Ok(watermark)
}

/// Events after `cmd.after` that the caller may see, in commit order.
pub async fn list_changes(
    s: &Services,
    ctx: &RequestContext,
    cmd: &ListChanges,
) -> Result<ChangePage, AppError> {
    let drives = readable_drives(s, ctx, cmd.drive).await?;
    let limit = cmd.limit.clamp(1, MAX_PAGE_SIZE);
    let mut tx = s.uow.begin().await?;
    let reader = tx.event_reader();
    let up_to = reader.safe_watermark().await?;
    if up_to <= cmd.after {
        return Ok(ChangePage {
            events: Vec::new(),
            next: cmd.after,
        });
    }
    let query = EventQuery {
        tenant: ctx.tenant,
        after: cmd.after,
        up_to,
        drives: Some(drives),
        visible_to: Some(ctx.subject.clone()),
        limit,
    };
    let events = reader.read(&query).await?;
    tx.commit().await?;
    let next = match events.last() {
        Some(last) if events.len() == usize::from(limit) => last.seq,
        _ => up_to,
    };
    Ok(ChangePage { events, next })
}

/// The drives whose events the caller may see: `only` if they can read it, else every drive
/// they can read.
async fn readable_drives(
    s: &Services,
    ctx: &RequestContext,
    only: Option<DriveId>,
) -> Result<Vec<DriveId>, AppError> {
    if let Some(drive) = only {
        authorize_drive(s, ctx, drive, Access::Read).await?;
        return Ok(vec![drive]);
    }
    let drives = s.authz.readable_drives(ctx).await?;
    Ok(drives.into_iter().map(|(drive, _)| drive).collect())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test code")]
mod tests;
