//! A paged operator list (tenants, moves): the rows loaded so far, the cursor, and the token of
//! the next page. Moving past the last row loads the next page (decision K9's "load more at the
//! end of the table"); at most [`MAX_ROWS`] rows are held, the oldest page dropped first (K19).
//!
//! The list refreshes its first page on its schedule only while no later page is loaded, so a
//! refresh never pulls the rows from under someone reading page three; `Ctrl+r` reloads from
//! the first page.

use std::time::Duration;

use time::OffsetDateTime;

use super::live::{Clock, Live};
use crate::keys::Action;
use crate::remote::RemoteError;
use crate::remote::operator::types::ShardFailed;

/// The most rows a table holds.
pub const MAX_ROWS: usize = 2_000;

/// What a page says besides its rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Meta {
    pub generated_at: OffsetDateTime,
    /// Shards whose sizes the page lacks.
    pub shards_failed: Vec<ShardFailed>,
}

impl Meta {
    /// What the rows of this page and of `later` say together: the oldest generation time,
    /// and every shard either page lacks.
    fn merged(&self, later: Self) -> Self {
        let mut shards_failed = self.shards_failed.clone();
        for failed in later.shards_failed {
            if !shards_failed.iter().any(|f| f.shard == failed.shard) {
                shards_failed.push(failed);
            }
        }
        Self {
            generated_at: self.generated_at.min(later.generated_at),
            shards_failed,
        }
    }
}

/// One answered page: what it says, its rows, and the next page's token.
pub type Page<R> = (Meta, Vec<R>, Option<String>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paged<R> {
    pub live: Live<Meta>,
    pub rows: Vec<R>,
    next: Option<String>,
    /// Pages loaded since the first.
    pages: usize,
    /// The request in flight asks for the next page, not the first.
    more: bool,
    pub cursor: usize,
    /// Rows were dropped from the top to stay within [`MAX_ROWS`].
    pub dropped: bool,
}

impl<R> Paged<R> {
    pub const fn every(interval: Duration) -> Self {
        Self {
            live: Live::every(interval),
            rows: Vec::new(),
            next: None,
            pages: 0,
            more: false,
            cursor: 0,
            dropped: false,
        }
    }

    /// The ID of a refresh of the first page to send now, if one is due.
    pub fn poll(&mut self, clock: &mut Clock, visible: bool) -> Option<u64> {
        if self.pages > 1 {
            return None;
        }
        let id = self.live.poll(clock, visible)?;
        self.more = false;
        Some(id)
    }

    /// `Ctrl+r`: reload the first page. Nothing happens while a request is in flight, so its
    /// reply still lands where it was asked for.
    pub fn retry(&mut self, clock: &mut Clock) -> Option<u64> {
        if self.live.poller.in_flight() || !self.live.retry(clock) {
            return None;
        }
        self.pages = 0;
        self.poll(clock, true)
    }

    /// The query changed: drop the rows and load its first page, now unless the schedule holds
    /// it (then a later [`Paged::poll`] sends it).
    pub fn restart(&mut self, clock: &mut Clock) -> Option<u64> {
        self.rows.clear();
        self.cursor = 0;
        self.pages = 0;
        self.next = None;
        self.more = false;
        self.dropped = false;
        self.live.requery(clock)
    }

    /// The request ID and token of the next page, when there is one and the schedule lets a
    /// request go now (nothing in flight, no backoff, no 403 stop).
    pub fn more(&mut self, clock: &mut Clock) -> Option<(u64, String)> {
        let token = self.next.clone()?;
        let id = self.live.send(clock)?;
        self.more = true;
        Some((id, token))
    }

    /// More rows than those loaded exist.
    pub fn has_more(&self) -> bool {
        self.next.is_some()
    }

    /// Takes the answer to request `id`; returns its error when it is the current request's.
    pub fn accept(
        &mut self,
        id: u64,
        now: Duration,
        result: Result<Page<R>, RemoteError>,
    ) -> Option<RemoteError> {
        let mut answered = None;
        let earlier = self.more.then_some(self.live.data.as_ref()).flatten();
        let result = result.map(|(meta, rows, next)| {
            answered = Some((rows, next));
            match earlier {
                Some(earlier) => earlier.merged(meta),
                None => meta,
            }
        });
        if !self.live.accept(id, now, result) {
            return None;
        }
        if let Some((rows, next)) = answered {
            self.store(rows, next);
        }
        self.live.error.clone()
    }

    fn store(&mut self, rows: Vec<R>, next: Option<String>) {
        if self.more {
            self.rows.extend(rows);
            self.pages += 1;
        } else {
            self.rows = rows;
            self.pages = 1;
        }
        self.more = false;
        self.next = next;
        let excess = self.rows.len().saturating_sub(MAX_ROWS);
        if excess > 0 {
            self.rows.drain(..excess);
            self.cursor = self.cursor.saturating_sub(excess);
            self.dropped = true;
        }
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
    }

    /// Moves the cursor for a list key; `true` when it pushed past the last row and the next
    /// page should load.
    pub fn step(&mut self, action: Action) -> bool {
        let last = self.rows.len().saturating_sub(1);
        match action {
            Action::Down | Action::Bottom if self.cursor >= last => return self.has_more(),
            Action::Down => self.cursor += 1,
            Action::Up => self.cursor = self.cursor.saturating_sub(1),
            Action::Top => self.cursor = 0,
            Action::Bottom => self.cursor = last,
            _ => {}
        }
        false
    }

    /// Forgets everything for a new session.
    pub fn forget(&mut self) {
        let interval = self.live.poller.interval();
        *self = Self::every(interval);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(1);

    fn page(rows: std::ops::Range<u32>, next: Option<&str>) -> Page<u32> {
        let meta = Meta {
            generated_at: OffsetDateTime::UNIX_EPOCH,
            shards_failed: Vec::new(),
        };
        (meta, rows.collect(), next.map(Into::into))
    }

    #[test]
    fn the_end_of_the_table_loads_the_next_page_and_appends_it() {
        let mut clock = Clock::default();
        let mut list = Paged::every(60 * S);
        let first = list.poll(&mut clock, true).unwrap();
        assert_eq!(list.accept(first, S, Ok(page(0..3, Some("o3")))), None);
        assert!(!list.step(Action::Down));
        assert!(!list.step(Action::Bottom));
        assert!(list.step(Action::Down), "past the last row");
        let (id, token) = list.more(&mut clock).unwrap();
        assert_eq!(token, "o3");
        assert_eq!(list.more(&mut clock), None, "single-flight");
        list.accept(id, S, Ok(page(3..5, None)));
        assert_eq!(list.rows, [0, 1, 2, 3, 4]);
        assert!(!list.step(Action::Bottom));
        assert_eq!(list.cursor, 4);
        assert!(!list.step(Action::Down), "no more pages");
    }

    #[test]
    fn the_schedule_refreshes_only_a_single_page_and_ctrl_r_starts_over() {
        let mut clock = Clock::default();
        let mut list = Paged::every(S);
        let first = list.poll(&mut clock, true).unwrap();
        list.accept(first, S, Ok(page(0..2, Some("o2"))));
        let (id, _) = list.more(&mut clock).unwrap();
        list.accept(id, S, Ok(page(2..4, None)));
        clock.now = 10 * S;
        assert_eq!(list.poll(&mut clock, true), None, "two pages loaded");
        let id = list.retry(&mut clock).unwrap();
        list.accept(id, 10 * S, Ok(page(0..2, Some("o2"))));
        assert_eq!(list.rows, [0, 1]);
    }

    #[test]
    fn a_failure_keeps_the_rows_and_a_restart_drops_them() {
        let mut clock = Clock::default();
        let mut list = Paged::every(S);
        let first = list.poll(&mut clock, true).unwrap();
        list.accept(first, S, Ok(page(0..2, None)));
        clock.now = 3 * S;
        let id = list.poll(&mut clock, true).unwrap();
        let limited = RemoteError::RateLimited { retry_after: None };
        assert_eq!(list.accept(id, 3 * S, Err(limited.clone())), Some(limited));
        assert_eq!(list.rows, [0, 1]);
        assert!(list.live.stale());
        assert_eq!(list.restart(&mut clock), None, "backing off until 5 s");
        assert!(list.rows.is_empty() && list.live.data.is_none());
        clock.now = 5 * S;
        let id = list
            .poll(&mut clock, true)
            .expect("the new query, once due");
        assert_eq!(list.accept(id, 5 * S, Ok(page(5..6, None))), None);
        assert_eq!(list.rows, [5]);
    }

    #[test]
    fn a_retry_after_holds_filters_and_paging_too() {
        let mut clock = Clock::default();
        let mut list = Paged::every(5 * S);
        let first = list.poll(&mut clock, true).unwrap();
        list.accept(first, S, Ok(page(0..3, Some("o3"))));
        let (id, _) = list.more(&mut clock).unwrap();
        let limited = RemoteError::RateLimited {
            retry_after: Some(30 * S),
        };
        list.accept(id, S, Err(limited));
        for second in [2, 15, 30] {
            clock.now = second * S;
            assert_eq!(
                list.more(&mut clock),
                None,
                "page past the end at {second} s"
            );
        }
        assert_eq!(list.restart(&mut clock), None, "filter at 30 s");
        assert_eq!(list.poll(&mut clock, true), None);
        clock.now = 31 * S;
        assert!(
            list.poll(&mut clock, true).is_some(),
            "due after Retry-After"
        );
    }

    #[test]
    fn a_filter_during_a_refresh_sends_nothing_until_it_lands() {
        let mut clock = Clock::default();
        let mut list = Paged::every(60 * S);
        let refresh = list.poll(&mut clock, true).unwrap();
        assert_eq!(list.restart(&mut clock), None, "one request in flight");
        assert_eq!(list.poll(&mut clock, true), None);
        assert_eq!(list.accept(refresh, S, Ok(page(0..3, None))), None);
        assert!(list.rows.is_empty(), "the old filter's rows are dropped");
        clock.now = S;
        let id = list.poll(&mut clock, true).expect("the new filter's page");
        list.accept(id, S, Ok(page(7..8, None)));
        assert_eq!(list.rows, [7]);
    }

    #[test]
    fn ctrl_r_during_a_next_page_changes_nothing() {
        let mut clock = Clock::default();
        let mut list = Paged::every(60 * S);
        let first = list.poll(&mut clock, true).unwrap();
        list.accept(first, S, Ok(page(0..2, Some("o2"))));
        let (id, _) = list.more(&mut clock).unwrap();
        clock.now = 5 * S;
        assert_eq!(list.retry(&mut clock), None);
        list.accept(id, 5 * S, Ok(page(2..4, None)));
        assert_eq!(list.rows, [0, 1, 2, 3]);
        clock.now = 120 * S;
        assert_eq!(list.poll(&mut clock, true), None, "two pages: no refresh");
    }

    #[test]
    fn the_shards_a_page_lacks_add_up_across_pages() {
        let failed = |shard: &str| ShardFailed {
            shard: shard.into(),
            reason: "timeout".into(),
        };
        let mut clock = Clock::default();
        let mut list = Paged::every(60 * S);
        let id = list.poll(&mut clock, true).unwrap();
        let (mut meta, rows, next) = page(0..2, Some("o2"));
        meta.shards_failed = vec![failed("s3")];
        list.accept(id, S, Ok((meta, rows, next)));
        let (id, _) = list.more(&mut clock).unwrap();
        let (mut meta, rows, next) = page(2..4, None);
        meta.generated_at += time::Duration::seconds(5);
        meta.shards_failed = vec![failed("s2"), failed("s3")];
        list.accept(id, S, Ok((meta, rows, next)));
        let meta = list.live.data.unwrap();
        assert_eq!(meta.shards_failed, [failed("s3"), failed("s2")]);
        assert_eq!(meta.generated_at, OffsetDateTime::UNIX_EPOCH, "the oldest");
    }

    #[test]
    fn the_oldest_rows_go_past_the_cap() {
        let mut clock = Clock::default();
        let mut list = Paged::every(S);
        let id = list.poll(&mut clock, true).unwrap();
        let next = Some("o1500");
        list.accept(id, S, Ok(page(0..1_500, next)));
        list.cursor = 1_499;
        let (id, _) = list.more(&mut clock).unwrap();
        list.accept(id, S, Ok(page(1_500..2_600, None)));
        assert_eq!(list.rows.len(), MAX_ROWS);
        assert_eq!(list.rows[0], 600);
        assert_eq!(list.cursor, 899, "the cursor stays on its row");
        assert!(list.dropped);
    }
}
