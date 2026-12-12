//! The change feed in the fake, with a persisted cursor like the TUI's cursor file: events
//! before the committed cursor are never handed out again, those after it come back until
//! committed, even to a new session on the same fake (a restart). Events on nodes the caller
//! cannot read are skipped, as the server filters them.

use std::time::Duration;

use time::OffsetDateTime;
use uuid::Uuid;

use super::{EPOCH, FakeRemote};
use crate::remote::{ActivityBatch, FeedEvent, UploadReceived};

/// How long [`crate::remote::Remote::next_activity`] waits before it answers that nothing
/// arrived, standing in for the server's polling interval.
pub const IDLE: Duration = Duration::from_millis(20);

/// Waits [`IDLE`] with a plain sleep. The fake answers on Termite worker threads (and in small
/// tests), where blocking is harmless, while a tokio timer still pending when a test's runtime
/// shuts down would panic that worker.
pub(super) fn idle() {
    std::thread::sleep(IDLE);
}

#[derive(Debug, Default)]
pub(super) struct FakeFeed {
    /// Every event, with whether the caller can read its node.
    events: Vec<(FeedEvent, bool)>,
    /// The persisted cursor: the number of events already handled.
    committed: usize,
    /// The cursor after the batch handed out last, until it is committed.
    handed_out: Option<usize>,
    /// The persisted cursor is past the feed's retention window.
    expired: bool,
}

impl FakeFeed {
    pub(super) fn next(&mut self) -> ActivityBatch {
        let end = self.events.len();
        self.handed_out = None;
        if std::mem::take(&mut self.expired) {
            self.committed = end;
            return ActivityBatch {
                events: Vec::new(),
                missed: true,
                ..ActivityBatch::default()
            };
        }
        let events: Vec<FeedEvent> = self.events[self.committed..]
            .iter()
            .filter(|(_, readable)| *readable)
            .map(|(event, _)| event.clone())
            .collect();
        if events.is_empty() {
            // Nothing to hand out: the cursor moves at once.
            self.committed = end;
        } else {
            self.handed_out = Some(end);
        }
        ActivityBatch {
            events,
            missed: false,
            ..ActivityBatch::default()
        }
    }

    pub(super) fn commit(&mut self) {
        if let Some(cursor) = self.handed_out.take() {
            self.committed = cursor;
        }
    }
}

impl FakeRemote {
    /// Appends an event on a node the caller can read.
    pub fn push_activity(&self, event: FeedEvent) {
        self.lock().feed.events.push((event, true));
    }

    /// Appends an event on a node the caller cannot read: the feed never hands it out.
    pub fn push_unreadable_activity(&self, event: FeedEvent) {
        self.lock().feed.events.push((event, false));
    }

    /// Makes the persisted cursor too old: the next call restarts at the end of the feed and
    /// reports the gap.
    pub fn expire_activity_cursor(&self) {
        self.lock().feed.expired = true;
    }
}

/// A change of `kind` on the node `name`, `minute` minutes after the fake's epoch.
pub fn change(kind: &str, name: &str, minute: i64) -> FeedEvent {
    FeedEvent {
        kind: kind.into(),
        at: at(minute),
        actor: Some("alice".into()),
        file_id: Some(Uuid::from_u128(0xFEED)),
        name: Some(name.into()),
        upload: None,
    }
}

/// A `file_request.upload_received` notification: `uploader` sent `name` through one of the
/// caller's file requests.
pub fn upload_received(name: &str, uploader: &str, size: u64, minute: i64) -> FeedEvent {
    FeedEvent {
        kind: "file_request.upload_received".into(),
        actor: None,
        upload: Some(UploadReceived {
            uploader: uploader.into(),
            verified: false,
            size,
        }),
        ..change("", name, minute)
    }
}

fn at(minute: i64) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(EPOCH).unwrap_or(OffsetDateTime::UNIX_EPOCH)
        + time::Duration::minutes(minute)
}

/// The sample drive's recent activity.
pub(super) fn demo(fake: &FakeRemote) {
    fake.push_activity(change("file.created", "plan.md", 9 * 60));
    fake.push_activity(upload_received(
        "receipts.pdf",
        "Dana",
        182_000,
        9 * 60 + 30,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::FeedRemote;

    fn names(batch: &ActivityBatch) -> Vec<String> {
        batch.events.iter().filter_map(|e| e.name.clone()).collect()
    }

    #[tokio::test]
    async fn a_batch_comes_back_until_committed_and_unreadable_events_never_do() {
        let fake = FakeRemote::default();
        fake.push_activity(change("file.created", "a", 1));
        fake.push_unreadable_activity(change("file.created", "secret", 2));
        fake.push_activity(change("file.created", "b", 3));
        assert_eq!(names(&fake.next_activity().await.unwrap()), ["a", "b"]);
        assert_eq!(names(&fake.next_activity().await.unwrap()), ["a", "b"]);
        fake.commit_activity().await.unwrap();
        assert_eq!(
            fake.next_activity().await.unwrap(),
            ActivityBatch::default()
        );
    }

    #[tokio::test]
    async fn an_expired_cursor_reports_the_gap_and_restarts_at_the_end() {
        let fake = FakeRemote::default();
        fake.push_activity(change("file.created", "a", 1));
        fake.expire_activity_cursor();
        assert!(fake.next_activity().await.unwrap().missed);
        fake.push_activity(change("file.created", "b", 2));
        assert_eq!(names(&fake.next_activity().await.unwrap()), ["b"]);
    }
}
