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
//!   drives they read, and those of nodes they read through a share (task 3.3). Events of a
//!   quarantined node are hidden from everyone (decision B9). Hidden events are skipped and the
//!   position still advances past them. Kinds hidden from the feed (denials, keys, admin
//!   actions; decision A5) never are, and actor-only kinds (stars) only to their actor.
//! - **Retention**: [`purge::EventPurge`] deletes events past the window.

pub mod purge;
pub mod watch;

use std::collections::BTreeSet;

use rustdrive_domain::{
    Access, DriveId, Event, EventKind, EventSeq, FeedVisibility, NodeId, Permission, Timestamp,
};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::event_reader::{EventQuery, QuotaAudience};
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
    /// Only these kinds (phase 5, `GET /v1/changes/watch?kinds=`); `None` for every kind.
    /// Other kinds are skipped like hidden events: the position still advances past them.
    pub kinds: Option<BTreeSet<EventKind>>,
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
    /// Where the next listing resumes.
    pub next: FeedPosition,
    /// Nothing is left before the watermark: poll again later. Otherwise more events, visible
    /// or not, wait after `next`, even when the page is short or empty (the call stopped at
    /// [`SCAN_BUDGET`]): call again at once.
    pub up_to_date: bool,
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
/// Events are read in batches of [`FEED_BATCH`] up to the safe watermark, only from the drives
/// whose events the caller may see ([`Visibility`]), and filtered by what the caller may read
/// now; hidden events are skipped, and the position still advances past them. Reading stops
/// when the page is full, at the watermark, or after [`SCAN_BUDGET`] events, so one call never
/// walks an unbounded backlog of changes the caller cannot see.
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
    if visibility.drives.is_empty() && visibility.quota.is_none() {
        // No drive whose events the caller may see, and no quota event: nothing to read.
        page.at_end = true;
    }
    while let Some(after) = page.resume_from() {
        let batch = read_batch(s, ctx, &visibility, after, up_to).await?;
        let mut shown = visibility.filter(s, ctx, &batch).await?;
        if let Some(kinds) = &cmd.kinds {
            keep_kinds(kinds, &batch, &mut shown);
        }
        page.add(batch, &shown);
    }
    Ok(page.finish())
}

/// Hides the events of `batch` whose kind is not in `kinds`.
fn keep_kinds(kinds: &BTreeSet<EventKind>, batch: &[Event], shown: &mut [bool]) {
    for (event, shown) in batch.iter().zip(shown.iter_mut()) {
        *shown &= kinds.contains(&event.kind);
    }
}

/// Events read per round, whatever the page size, so a small page over a hidden backlog does
/// not cost one round trip per event.
pub const FEED_BATCH: u16 = 1000;

/// Most events one call reads, visible or not.
pub const SCAN_BUDGET: usize = 10_000;

/// The safe watermark, in its own transaction.
async fn watermark(s: &Services) -> Result<EventSeq, AppError> {
    let mut tx = s.uow.begin().await?;
    let up_to = tx.event_reader().safe_watermark().await?;
    tx.commit().await?;
    Ok(up_to)
}

/// Up to [`FEED_BATCH`] feed-visible events in `(after, up_to]` of the drives `visibility`
/// may show.
async fn read_batch(
    s: &Services,
    ctx: &RequestContext,
    visibility: &Visibility,
    after: EventSeq,
    up_to: EventSeq,
) -> Result<Vec<Event>, AppError> {
    let query = EventQuery {
        tenant: ctx.tenant,
        after,
        up_to,
        drives: Some(visibility.drives.iter().copied().collect()),
        visible_to: Some(ctx.subject.clone()),
        quota: visibility.quota,
        limit: FEED_BATCH,
    };
    let mut tx = s.uow.begin().await?;
    let events = tx.event_reader().read(&query).await?;
    tx.commit().await?;
    Ok(events)
}

/// What the caller may see of the feed now (access-control spec, "Change feed filtered by
/// current access").
///
/// - Events are read only from the drives the caller reads and the drives holding a node
///   shared with them ([`TreeRepo::shared_drives`](crate::ports::TreeRepo::shared_drives)), so
///   other drives' events are never read. Tenant-level events are hidden.
/// - Quota events (no drive, no node) are read only for a feed not narrowed to a drive: every
///   one for a holder of `drive.admin.quotas`, the user-scope ones naming the caller for anyone
///   else (quotas Q14). The read itself selects them; the filter keeps them.
/// - An event of a quarantined node is hidden (decision B9).
/// - An event of a drive the caller reads is shown: reading a drive means reading every node
///   in it, including deleted ones.
/// - Otherwise an event of a node is shown while the caller can read that node now (one bulk
///   check per batch of distinct nodes). A node that no longer exists is unreadable, so the
///   deletion of a node read only through a share is not shown (`docs/api/changes.md`).
#[derive(Debug)]
struct Visibility {
    /// Drives read whole.
    whole: BTreeSet<DriveId>,
    /// Every drive whose events may be shown: `whole` and the drives of shared nodes.
    drives: BTreeSet<DriveId>,
    /// The quota events the caller may see; `None` for a feed narrowed to a drive.
    quota: Option<QuotaAudience>,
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
            let whole = BTreeSet::from([drive]);
            return Ok(Self {
                drives: whole.clone(),
                whole,
                quota: None,
            });
        }
        let readable = s.authz.readable_drives(ctx).await?;
        let whole: BTreeSet<DriveId> = readable.into_iter().map(|(drive, _)| drive).collect();
        let mut tx = s.uow.begin().await?;
        let shared = tx.tree().shared_drives(ctx.tenant, &ctx.subject).await?;
        tx.rollback().await?;
        let drives = whole.iter().copied().chain(shared).collect();
        let quota = Some(QuotaAudience {
            admin: ctx.has_permission(Permission::AdminQuotas),
        });
        Ok(Self {
            whole,
            drives,
            quota,
        })
    }

    fn whole(&self, event: &Event) -> bool {
        event.drive.is_some_and(|d| self.whole.contains(&d))
    }

    /// Whether each event of `batch` is shown, in order.
    async fn filter(
        &self,
        s: &Services,
        ctx: &RequestContext,
        batch: &[Event],
    ) -> Result<Vec<bool>, AppError> {
        let nodes: BTreeSet<NodeId> = batch.iter().filter_map(|e| e.node).collect();
        let to_check: BTreeSet<NodeId> =
            batch.iter().filter_map(|e| self.node_to_check(e)).collect();
        let states = node_states(s, ctx, &nodes, &to_check).await?;
        Ok(batch
            .iter()
            .map(|e| {
                is_quota(e) || (!states.quarantined(e) && (self.whole(e) || states.readable(e)))
            })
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

/// A quota event: the read selected it for this caller already.
fn is_quota(event: &Event) -> bool {
    event.kind.feed_visibility() == FeedVisibility::Quota
}

/// What a batch's events need to know about their nodes now.
struct NodeStates {
    quarantined: BTreeSet<NodeId>,
    readable: BTreeSet<NodeId>,
}

impl NodeStates {
    fn quarantined(&self, event: &Event) -> bool {
        event.node.is_some_and(|n| self.quarantined.contains(&n))
    }

    fn readable(&self, event: &Event) -> bool {
        event.node.is_some_and(|n| self.readable.contains(&n))
    }
}

/// Which of `nodes` are quarantined, and which of `to_check` the caller can read now (missing
/// and quarantined nodes are not): one read of each kind and one bulk check per batch.
async fn node_states(
    s: &Services,
    ctx: &RequestContext,
    nodes: &BTreeSet<NodeId>,
    to_check: &BTreeSet<NodeId>,
) -> Result<NodeStates, AppError> {
    if nodes.is_empty() {
        return Ok(NodeStates {
            quarantined: BTreeSet::new(),
            readable: BTreeSet::new(),
        });
    }
    let ids: Vec<NodeId> = nodes.iter().copied().collect();
    let checked: Vec<NodeId> = to_check.iter().copied().collect();
    let mut tx = s.uow.begin().await?;
    let quarantined = tx.tree().quarantined_among(ctx.tenant, &ids).await?;
    let live = if checked.is_empty() {
        Vec::new()
    } else {
        tx.tree().get_many(ctx.tenant, &checked).await?
    };
    tx.rollback().await?;
    let allowed = s.authz.readable_nodes(ctx, &live).await?;
    Ok(NodeStates {
        quarantined: quarantined.into_iter().collect(),
        readable: live
            .iter()
            .zip(allowed)
            .filter_map(|(node, ok)| ok.then_some(node.id))
            .collect(),
    })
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
        self.at_end = batch.len() < usize::from(FEED_BATCH);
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
            up_to_date: self.at_end,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test code")]
mod tests;
