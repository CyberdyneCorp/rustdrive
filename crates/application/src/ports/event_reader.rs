//! Reads the event log in commit order. Reached through [`crate::uow::Tx::event_reader`].
//!
//! Sequence numbers are assigned at insert, but transactions commit in another order. Readers
//! therefore stop at the safe watermark: no transaction that could still commit a lower
//! sequence number is in flight (see `migrations/0250_events_feed.sql` for how Postgres
//! tracks it).

use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{
    DriveId, Event, EventKind, EventSeq, FeedVisibility, NodeId, SubjectId, TenantId, Timestamp,
};

use crate::error::AppError;

/// Events of one tenant in `(after, up_to]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventQuery {
    pub tenant: TenantId,
    pub after: EventSeq,
    /// Normally the safe watermark.
    pub up_to: EventSeq,
    /// Only these drives; `None` for all. Tenant-level events (no drive) are excluded when set.
    pub drives: Option<Vec<DriveId>>,
    /// Applies change-feed visibility for this caller: kinds hidden from the feed are left out,
    /// and actor-only kinds (stars) are kept only when this caller is the actor. `None` returns
    /// every kind.
    pub visible_to: Option<SubjectId>,
    /// Quota events (which belong to no drive) this caller may see, whatever `drives` says;
    /// `None`: none, unless `visible_to` and `drives` are both `None`.
    pub quota: Option<QuotaAudience>,
    pub limit: u16,
}

/// Who reads quota events (quotas Q14): a holder of `drive.admin.quotas` sees every one; any
/// other caller (`visible_to`) only the user-scope events naming them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuotaAudience {
    pub admin: bool,
}

/// The user a user-scope quota event names (its `subject` field).
pub fn quota_subject(event: &Event) -> Option<&str> {
    event.payload.get("subject").and_then(|s| s.as_str())
}

impl EventQuery {
    /// Whether `event` belongs in the result (ignoring `limit`). The reference for adapters
    /// that filter in their query language.
    pub fn matches(&self, event: &Event) -> bool {
        event.tenant == self.tenant
            && event.seq > self.after
            && event.seq <= self.up_to
            && ((self.in_drives(event) && self.visible(event)) || self.quota_visible(event))
    }

    /// A quota event this query's [`QuotaAudience`] may see.
    fn quota_visible(&self, event: &Event) -> bool {
        let Some(audience) = self.quota else {
            return false;
        };
        let named = |caller: &SubjectId| quota_subject(event) == Some(caller.as_str());
        event.drive.is_none()
            && event.kind.feed_visibility() == FeedVisibility::Quota
            && (audience.admin || self.visible_to.as_ref().is_some_and(named))
    }

    fn in_drives(&self, event: &Event) -> bool {
        match &self.drives {
            None => true,
            Some(drives) => event.drive.is_some_and(|d| drives.contains(&d)),
        }
    }

    fn visible(&self, event: &Event) -> bool {
        let Some(caller) = &self.visible_to else {
            return true;
        };
        match event.kind.feed_visibility() {
            FeedVisibility::Readers => true,
            FeedVisibility::Actor => event.actor.as_ref() == Some(caller),
            // Quota events only through `quota` (`quota_visible`).
            FeedVisibility::Hidden | FeedVisibility::Quota => false,
        }
    }
}

#[async_trait]
pub trait EventReader: Send {
    /// The highest sequence below which every event is committed or rolled back. May wait
    /// briefly for in-flight writers; answers `unavailable` if they do not finish in time.
    async fn safe_watermark(&mut self) -> Result<EventSeq, AppError>;

    /// [`Self::safe_watermark`], waiting at most `max_wait` for in-flight writers.
    async fn safe_watermark_within(&mut self, max_wait: Duration) -> Result<EventSeq, AppError>;

    /// Matching events in sequence order.
    async fn read(&mut self, query: &EventQuery) -> Result<Vec<Event>, AppError>;

    /// The tenants, across the whole log, with an event of one of `kinds` whose `seq` is in
    /// `(after, up_to]`, each once. Node-local consumers of the event bus use it (the decision
    /// cache's invalidation).
    async fn tenants_with_kinds(
        &mut self,
        after: EventSeq,
        up_to: EventSeq,
        kinds: &[EventKind],
    ) -> Result<Vec<TenantId>, AppError>;

    /// The events of `node` in `tenant` with one of `kinds` written at or after `since`, in
    /// sequence order, committed ones only (no watermark). For a short, recent window: the
    /// read goes by time (the WebDAV safe-save merge looks back `dav.safe_save_window_seconds`).
    async fn recent_for_node(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        kinds: &[EventKind],
        since: Timestamp,
    ) -> Result<Vec<Event>, AppError>;

    /// The oldest event of `tenant` still retained. Informational (operations, tests): the feed
    /// does not use it to expire cursors, because a gap before it may hold only other tenants'
    /// events. Cursors expire by the age of their position instead (`usecases::changes`).
    async fn oldest(&mut self, tenant: TenantId) -> Result<Option<EventSeq>, AppError>;

    /// Deletes up to `limit` events older than `before` in any tenant (retention). Returns how
    /// many were deleted.
    async fn purge_before(&mut self, before: Timestamp, limit: u32) -> Result<u64, AppError>;
}
