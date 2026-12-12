//! One operator answer kept on screen (decisions K7 and K18): the last answer, the error of the
//! last refresh, and its polling schedule.
//!
//! A refresh that fails keeps the last answer: the screen then shows it as stale, with the time
//! it was generated, instead of emptying it. Only the reply to the request in flight counts, so
//! a reply to a request the screen has since replaced (another filter, an ended session) is
//! dropped.

use std::time::Duration;

use crate::refresh::Poller;
use crate::remote::RemoteError;

/// The console's clock and the operator screens' request counter.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Clock {
    /// Time since the session started, from the last tick.
    pub now: Duration,
    /// The last request ID handed out.
    last: u64,
}

impl Clock {
    /// A new request ID.
    pub fn issue(&mut self) -> u64 {
        self.last += 1;
        self.last
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Live<T> {
    pub data: Option<T>,
    /// Why the last refresh failed; cleared by the next answer.
    pub error: Option<RemoteError>,
    pub poller: Poller,
    /// The request in flight.
    pending: Option<u64>,
}

impl<T> Live<T> {
    /// Refreshed every `interval` while visible, first at once.
    pub const fn every(interval: Duration) -> Self {
        Self {
            data: None,
            error: None,
            poller: Poller::every(interval),
            pending: None,
        }
    }

    /// The ID of a request to send now, if one is due for a screen that is (or is not)
    /// `visible`.
    pub fn poll(&mut self, clock: &mut Clock, visible: bool) -> Option<u64> {
        if !self.poller.poll(clock.now, visible) {
            return None;
        }
        let id = clock.issue();
        self.pending = Some(id);
        Some(id)
    }

    /// Forgets the schedule and the request in flight, and returns the ID of a request to send
    /// now: the query changed, so the next answer replaces the data.
    pub fn restart(&mut self, clock: &mut Clock) -> u64 {
        self.poller.reset();
        self.poller.poll(clock.now, true);
        let id = clock.issue();
        self.pending = Some(id);
        id
    }

    /// `Ctrl+r`: whether a refresh may run now (at most once a second, also after a denial).
    pub fn retry(&mut self, clock: &Clock) -> bool {
        self.poller.retry(clock.now)
    }

    /// Drops the data and the error: the screen now shows something else.
    pub fn clear(&mut self) {
        self.data = None;
        self.error = None;
    }

    /// Takes the answer to request `id`: `false` (and nothing changes) when it is not the
    /// request in flight. A failure keeps the last answer.
    pub fn accept(&mut self, id: u64, now: Duration, result: Result<T, RemoteError>) -> bool {
        if self.pending != Some(id) {
            return false;
        }
        self.pending = None;
        match result {
            Ok(data) => {
                self.poller.succeeded(now);
                self.data = Some(data);
                self.error = None;
            }
            Err(error) => {
                self.poller.failed(now, &error);
                self.error = Some(error);
            }
        }
        true
    }

    /// The last refresh failed but an earlier answer is still shown.
    pub fn stale(&self) -> bool {
        self.data.is_some() && self.error.is_some()
    }

    /// Forgets everything for a new session; the request in flight is dropped when it answers.
    pub fn forget(&mut self) {
        let interval = self.poller.interval();
        *self = Self::every(interval);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(1);

    #[test]
    fn only_the_reply_in_flight_counts_and_a_failure_keeps_the_answer() {
        let mut clock = Clock::default();
        let mut live = Live::every(5 * S);
        let first = live.poll(&mut clock, true).unwrap();
        assert!(live.accept(first, S, Ok(1)));
        assert!(!live.accept(first, S, Ok(2)), "answered already");
        clock.now = 6 * S;
        let second = live.poll(&mut clock, true).unwrap();
        let unavailable = RemoteError::Unavailable { retry_after: None };
        assert!(live.accept(second, 6 * S, Err(unavailable.clone())));
        assert_eq!(
            (live.data, live.error.clone()),
            (Some(1), Some(unavailable))
        );
        assert!(live.stale());
    }

    #[test]
    fn a_restart_replaces_the_request_in_flight() {
        let mut clock = Clock::default();
        let mut live: Live<u8> = Live::every(60 * S);
        let old = live.poll(&mut clock, true).unwrap();
        let new = live.restart(&mut clock);
        assert!(!live.accept(old, S, Ok(1)));
        assert!(live.accept(new, S, Ok(2)));
        assert_eq!(live.data, Some(2));
        assert_eq!(
            live.poll(&mut clock, true),
            None,
            "the next one is a minute away"
        );
    }

    #[test]
    fn hidden_screens_send_nothing_and_forget_drops_the_reply_in_flight() {
        let mut clock = Clock::default();
        let mut live: Live<u8> = Live::every(5 * S);
        assert_eq!(live.poll(&mut clock, false), None);
        let id = live.poll(&mut clock, true).unwrap();
        live.forget();
        assert!(!live.accept(id, S, Ok(1)));
        assert_eq!(live.poller.interval(), 5 * S);
    }
}
