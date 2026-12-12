//! One operator answer kept on screen (decisions K7 and K18): the last answer, the error of the
//! last refresh, and its polling schedule.
//!
//! A refresh that fails keeps the last answer: the screen then shows it as stale, with the time
//! it was generated, instead of emptying it. Only the reply to the request in flight counts, so
//! a reply to a request from an ended session is dropped.
//!
//! A new query (a filter, the next page) never bypasses the schedule: while a request is in
//! flight, a backoff or `Retry-After` runs, or a 403 stopped the polling, nothing is sent. A
//! query changed during a request goes out after its reply lands, and that reply (the old
//! query's rows) is dropped.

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
    /// The request in flight asks for a query the screen has since replaced.
    superseded: bool,
}

impl<T> Live<T> {
    /// Refreshed every `interval` while visible, first at once.
    pub const fn every(interval: Duration) -> Self {
        Self {
            data: None,
            error: None,
            poller: Poller::every(interval),
            pending: None,
            superseded: false,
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

    /// The query changed: drops the data and returns the ID of a request to send now, unless
    /// the schedule holds it. A held query goes out on a later [`Live::poll`].
    pub fn requery(&mut self, clock: &mut Clock) -> Option<u64> {
        self.clear();
        self.superseded = self.pending.is_some();
        self.send(clock)
    }

    /// The ID of a request to send now for the same query (the next page), unless the schedule
    /// holds it (a request in flight, a backoff, a 403 stop).
    pub fn send(&mut self, clock: &mut Clock) -> Option<u64> {
        if !self.poller.hurry(clock.now) {
            return None;
        }
        self.poll(clock, true)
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

    /// Takes the answer to request `id`: `true` when it is now on screen. A failure keeps the
    /// last answer. A reply that is not the request in flight changes nothing. The reply to a
    /// replaced query still counts for the schedule (its failure shows and backs off), but its
    /// data is dropped, and the new query is due once nothing holds it.
    pub fn accept(&mut self, id: u64, now: Duration, result: Result<T, RemoteError>) -> bool {
        if self.pending != Some(id) {
            return false;
        }
        self.pending = None;
        let superseded = std::mem::take(&mut self.superseded);
        let shown = match result {
            Ok(_) if superseded => {
                self.poller.succeeded(now);
                false
            }
            Ok(data) => {
                self.poller.succeeded(now);
                self.data = Some(data);
                self.error = None;
                true
            }
            Err(error) => {
                self.poller.failed(now, &error);
                self.error = Some(error);
                true
            }
        };
        if superseded {
            self.poller.hurry(now);
        }
        shown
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
    fn a_new_query_waits_for_the_request_in_flight_and_drops_its_reply() {
        let mut clock = Clock::default();
        let mut live: Live<u8> = Live::every(60 * S);
        let old = live.poll(&mut clock, true).unwrap();
        assert_eq!(live.requery(&mut clock), None, "single-flight");
        assert!(!live.accept(old, S, Ok(1)), "the old query's answer");
        assert_eq!(live.data, None);
        clock.now = S;
        let new = live
            .poll(&mut clock, true)
            .expect("due once the old one landed");
        assert!(live.accept(new, S, Ok(2)));
        assert_eq!(live.data, Some(2));
        assert_eq!(
            live.poll(&mut clock, true),
            None,
            "the next one is a minute away"
        );
        let id = live.requery(&mut clock).expect("nothing holds it");
        assert!(live.accept(id, S, Ok(3)));
    }

    #[test]
    fn a_new_query_keeps_the_retry_after_and_the_403_stop() {
        let mut clock = Clock::default();
        let mut live: Live<u8> = Live::every(60 * S);
        let id = live.poll(&mut clock, true).unwrap();
        let limited = RemoteError::RateLimited {
            retry_after: Some(300 * S),
        };
        live.accept(id, Duration::ZERO, Err(limited));
        clock.now = 10 * S;
        assert_eq!(live.requery(&mut clock), None, "Retry-After holds");
        assert_eq!(live.send(&mut clock), None);
        assert_eq!(live.poll(&mut clock, true), None);
        clock.now = 300 * S;
        let id = live.poll(&mut clock, true).expect("due after Retry-After");
        let denied = RemoteError::Forbidden {
            message: "no".into(),
        };
        live.accept(id, clock.now, Err(denied));
        clock.now = 900 * S;
        assert_eq!(live.requery(&mut clock), None, "a 403 waits for Ctrl+r");
        assert!(live.retry(&clock));
        assert!(live.poll(&mut clock, true).is_some());
    }

    #[test]
    fn a_failure_of_a_replaced_query_still_backs_off() {
        let mut clock = Clock::default();
        let mut live: Live<u8> = Live::every(60 * S);
        let old = live.poll(&mut clock, true).unwrap();
        assert_eq!(live.requery(&mut clock), None);
        let unavailable = RemoteError::Unavailable {
            retry_after: Some(30 * S),
        };
        assert!(live.accept(old, S, Err(unavailable.clone())));
        assert_eq!(live.error, Some(unavailable));
        clock.now = 2 * S;
        assert_eq!(live.poll(&mut clock, true), None, "backing off");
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
