//! Change feed: start cursor and change listing in commit order, with read-time authorization
//! and retention (tasks 9.3, 9.4; `docs/api/changes.md`).
//!
//! - **Positions** are event sequence numbers. Listings stop at the safe watermark
//!   ([`EventReader::safe_watermark`](crate::ports::EventReader::safe_watermark)), so an event
//!   that commits late is never skipped: a position is only handed out once every lower
//!   number is final. Each position carries its time ([`FeedPosition::at`]); the HTTP layer
//!   signs positions into opaque cursors that expire `retention` after that time (410
//!   `cursor_expired`), however recently they were handed out.
//! - **Read-time authorization**: only events the caller can read *now* are returned: those of
//!   drives they read, and those of nodes they read through a share (task 3.3). Hidden events
//!   are skipped and the position still advances past them. Kinds hidden from the feed
//!   (denials, keys, admin actions; decision A5) never are, and actor-only kinds (stars) only
//!   to their actor.
//! - **Retention**: [`purge::EventPurge`] deletes events past the window.

pub mod purge;

use std::collections::BTreeSet;

use rustdrive_domain::{Access, DriveId, Event, EventSeq, NodeId, Timestamp};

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

/// A place in the feed and how old it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeedPosition {
    pub seq: EventSeq,
    /// No event after `seq` is older than this (up to transaction length, which the purge's
    /// `GRACE` covers): the time of the event at `seq`, or when `seq` was the end of the feed.
    /// A cursor for this position must expire `retention` after `at`, so it never outlives the
    /// events it resumes from.
    pub at: Timestamp,
}

/// One page of the feed.
#[derive(Debug, Clone, PartialEq)]
pub struct ChangePage {
    /// In commit order.
    pub events: Vec<Event>,
    /// Where the next listing resumes. A full page (`limit` events) means more may follow at
    /// once; a shorter one means the caller is up to date.
    pub next: FeedPosition,
}

/// The current end of the feed: listing from here returns only later changes.
pub async fn start_cursor(s: &Services, _ctx: &RequestContext) -> Result<FeedPosition, AppError> {
    let at = s.clock.now();
    let mut tx = s.uow.begin().await?;
    let seq = tx.event_reader().safe_watermark().await?;
    tx.commit().await?;
    Ok(FeedPosition { seq, at })
}

/// Events after `cmd.after` that the caller may see, in commit order.
///
/// Events are read in batches of `limit` up to the safe watermark and filtered by what the
/// caller may read now ([`Visibility`]); hidden events are skipped, and the position still
/// advances past them. Reading stops when the page is full, at the watermark, or after
/// [`SCAN_BUDGET`] events, so one call never walks an unbounded backlog of changes the caller
/// cannot see.
pub async fn list_changes(
    s: &Services,
    ctx: &RequestContext,
    cmd: &ListChanges,
) -> Result<ChangePage, AppError> {
    let visibility = Visibility::of(s, ctx, cmd.drive).await?;
    let limit = cmd.limit.clamp(1, MAX_PAGE_SIZE);
    let now = s.clock.now();
    let up_to = watermark(s).await?;
    let mut page = PageBuilder::new(cmd.after, up_to, usize::from(limit), now);
    while let Some(after) = page.resume_from() {
        let batch = read_batch(s, ctx, &visibility, after, up_to, limit).await?;
        let shown = visibility.filter(s, ctx, &batch).await?;
        page.add(batch, &shown);
    }
    Ok(page.finish())
}

/// Most events one call reads, visible or not.
pub const SCAN_BUDGET: usize = 10_000;

/// The safe watermark, in its own transaction.
async fn watermark(s: &Services) -> Result<EventSeq, AppError> {
    let mut tx = s.uow.begin().await?;
    let up_to = tx.event_reader().safe_watermark().await?;
    tx.commit().await?;
    Ok(up_to)
}

/// Up to `limit` feed-visible events in `(after, up_to]` of the drives `visibility` may show.
async fn read_batch(
    s: &Services,
    ctx: &RequestContext,
    visibility: &Visibility,
    after: EventSeq,
    up_to: EventSeq,
    limit: u16,
) -> Result<Vec<Event>, AppError> {
    let query = EventQuery {
        tenant: ctx.tenant,
        after,
        up_to,
        drives: visibility.only.map(|drive| vec![drive]),
        visible_to: Some(ctx.subject.clone()),
        limit,
    };
    let mut tx = s.uow.begin().await?;
    let events = tx.event_reader().read(&query).await?;
    tx.commit().await?;
    Ok(events)
}

/// What the caller may see of the feed now (access-control spec, "Change feed filtered by
/// current access").
///
/// - An event of a drive the caller reads is shown: reading a drive means reading every node
///   in it.
/// - Otherwise an event of a node is shown while the caller can read that node now (one bulk
///   check per batch of distinct nodes). A node that no longer exists or is quarantined
///   (decision B9) is unreadable.
/// - Anything else, including tenant-level events, is hidden.
#[derive(Debug)]
struct Visibility {
    /// Drives read whole.
    drives: BTreeSet<DriveId>,
    /// The `driveId` filter, which the caller reads whole.
    only: Option<DriveId>,
}

impl Visibility {
    /// 404 when `only` names a drive the caller cannot read.
    async fn of(
        s: &Services,
        ctx: &RequestContext,
        only: Option<DriveId>,
    ) -> Result<Self, AppError> {
        if let Some(drive) = only {
            authorize_drive(s, ctx, drive, Access::Read).await?;
            let drives = BTreeSet::from([drive]);
            return Ok(Self { drives, only });
        }
        let readable = s.authz.readable_drives(ctx).await?;
        let drives = readable.into_iter().map(|(drive, _)| drive).collect();
        Ok(Self { drives, only })
    }

    fn whole(&self, event: &Event) -> bool {
        event.drive.is_some_and(|d| self.drives.contains(&d))
    }

    /// Whether each event of `batch` is shown, in order.
    async fn filter(
        &self,
        s: &Services,
        ctx: &RequestContext,
        batch: &[Event],
    ) -> Result<Vec<bool>, AppError> {
        let nodes: BTreeSet<NodeId> = batch.iter().filter_map(|e| self.node_to_check(e)).collect();
        let readable = readable_nodes(s, ctx, &nodes).await?;
        Ok(batch
            .iter()
            .map(|e| self.whole(e) || self.node_to_check(e).is_some_and(|n| readable.contains(&n)))
            .collect())
    }

    /// The node whose current access decides `event`: a node event outside the drives read
    /// whole.
    fn node_to_check(&self, event: &Event) -> Option<NodeId> {
        match event.drive {
            Some(_) if !self.whole(event) => event.node,
            _ => None,
        }
    }
}

/// The subset of `ids` the caller can read now; missing and quarantined nodes are not.
async fn readable_nodes(
    s: &Services,
    ctx: &RequestContext,
    ids: &BTreeSet<NodeId>,
) -> Result<BTreeSet<NodeId>, AppError> {
    if ids.is_empty() {
        return Ok(BTreeSet::new());
    }
    let mut nodes = Vec::with_capacity(ids.len());
    let mut tx = s.uow.begin().await?;
    for id in ids {
        nodes.extend(tx.tree().get(ctx.tenant, *id).await?);
    }
    tx.rollback().await?;
    let readable = s.authz.readable_nodes(ctx, &nodes).await?;
    Ok(nodes
        .iter()
        .zip(readable)
        .filter_map(|(node, ok)| ok.then_some(node.id))
        .collect())
}

/// Collects one page and decides where the next one resumes.
struct PageBuilder {
    events: Vec<Event>,
    limit: usize,
    up_to: EventSeq,
    now: Timestamp,
    /// The last event read and accounted for: shown, or skipped as hidden.
    last: Option<(EventSeq, Timestamp)>,
    after: EventSeq,
    scanned: usize,
    /// No event after `after` is left before `up_to`.
    at_end: bool,
}

impl PageBuilder {
    fn new(after: EventSeq, up_to: EventSeq, limit: usize, now: Timestamp) -> Self {
        Self {
            events: Vec::new(),
            limit,
            up_to,
            now,
            last: None,
            after,
            scanned: 0,
            at_end: up_to <= after,
        }
    }

    /// Where the next batch starts, or `None` once the page is done.
    fn resume_from(&self) -> Option<EventSeq> {
        let done = self.at_end || self.events.len() == self.limit || self.scanned >= SCAN_BUDGET;
        (!done).then_some(self.after)
    }

    /// Takes the shown events of `batch` until the page is full.
    fn add(&mut self, batch: Vec<Event>, shown: &[bool]) {
        let read = batch.len();
        self.at_end = read < self.limit;
        for (event, show) in batch.into_iter().zip(shown) {
            if self.events.len() == self.limit {
                // The rest of the batch is read again by the next call.
                self.at_end = false;
                return;
            }
            self.scanned += 1;
            self.after = event.seq;
            self.last = Some((event.seq, event.at));
            if *show {
                self.events.push(event);
            }
        }
    }

    fn finish(self) -> ChangePage {
        let next = match self.last {
            // Stopped inside the backlog: the position is as old as the last event read.
            Some((seq, at)) if !self.at_end => FeedPosition {
                seq,
                at: at.min(self.now),
            },
            // Up to date: the watermark, or the caller's own position if nothing committed.
            _ => FeedPosition {
                seq: self.up_to.max(self.after),
                at: self.now,
            },
        };
        ChangePage {
            events: self.events,
            next,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test code")]
mod tests;
