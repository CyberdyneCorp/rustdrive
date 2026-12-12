//! Polite polling (decision K7): when a screen or tile asks the server again.
//!
//! A [`Poller`] keeps one screen's schedule on the console's clock (the elapsed time of
//! [`crate::Msg::Tick`]; `update` never reads a clock). A refresh is due only while its screen is
//! visible and the terminal has focus, with no request of the screen in flight (single-flight).
//! Failures back off from the interval, doubling up to [`MAX_BACKOFF`], and wait at least the
//! server's `Retry-After`. A 403 stops the polling until the user retries (`Ctrl+r`), which runs
//! at most once per [`MANUAL_GAP`].
//!
//! Use: on each tick, `if poller.poll(now, visible) { send the request }`; on its answer,
//! [`Poller::succeeded`] or [`Poller::failed`]; on `Ctrl+r`, [`Poller::retry`].

use std::time::Duration;

use crate::remote::RemoteError;

/// The longest wait after repeated failures.
pub const MAX_BACKOFF: Duration = Duration::from_mins(5);
/// The shortest time between two manual refreshes.
pub const MANUAL_GAP: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Poller {
    interval: Duration,
    /// When the next refresh is due; `None`: at once.
    due: Option<Duration>,
    in_flight: bool,
    /// Failures since the last success.
    failures: u32,
    /// A 403 stopped the polling until [`Poller::retry`].
    stopped: bool,
    last_manual: Option<Duration>,
}

impl Poller {
    /// A schedule that refreshes every `interval`, first at once.
    pub const fn every(interval: Duration) -> Self {
        Self {
            interval,
            due: None,
            in_flight: false,
            failures: 0,
            stopped: false,
            last_manual: None,
        }
    }

    pub fn interval(&self) -> Duration {
        self.interval
    }

    /// Changes the interval (keys poll faster while a rotation runs); the next refresh moves
    /// no later than one new interval from `now`.
    pub fn set_interval(&mut self, interval: Duration, now: Duration) {
        self.interval = interval;
        if self.failures == 0 {
            self.due = self.due.map(|due| due.min(now + interval));
        }
    }

    /// Whether a refresh is due at `now` for a screen that is (or is not) `visible`.
    pub fn is_due(&self, now: Duration, visible: bool) -> bool {
        visible && !self.in_flight && !self.stopped && self.due.is_none_or(|due| now >= due)
    }

    /// Starts a refresh when one is due: `true` means send the request now.
    pub fn poll(&mut self, now: Duration, visible: bool) -> bool {
        let due = self.is_due(now, visible);
        self.in_flight |= due;
        due
    }

    /// The refresh answered: the next one is an interval away.
    pub fn succeeded(&mut self, now: Duration) {
        self.in_flight = false;
        self.failures = 0;
        self.due = Some(now + self.interval);
    }

    /// The refresh failed: wait longer each time, at least as long as the server asked, or
    /// stop on a denial.
    pub fn failed(&mut self, now: Duration, error: &RemoteError) {
        self.in_flight = false;
        if matches!(error, RemoteError::Forbidden { .. }) {
            self.stopped = true;
            return;
        }
        self.failures = self.failures.saturating_add(1);
        let backoff = self
            .interval
            .saturating_mul(2_u32.saturating_pow(self.failures))
            .min(MAX_BACKOFF);
        let asked = match error {
            RemoteError::Unavailable { retry_after } | RemoteError::RateLimited { retry_after } => {
                retry_after.unwrap_or_default()
            }
            _ => Duration::ZERO,
        };
        self.due = Some(now + backoff.max(asked));
    }

    /// `Ctrl+r`: refresh at the next tick, also after a 403; `false` (and nothing changes)
    /// within [`MANUAL_GAP`] of the last one.
    pub fn retry(&mut self, now: Duration) -> bool {
        if self
            .last_manual
            .is_some_and(|last| now.saturating_sub(last) < MANUAL_GAP)
        {
            return false;
        }
        self.last_manual = Some(now);
        self.stopped = false;
        self.due = None;
        true
    }

    /// The query changed (a filter, the next page): make a refresh due at once, keeping the
    /// failures, the server's `Retry-After` and a 403 stop. `false` (and nothing changes) while
    /// one of those holds the schedule or a request is in flight.
    pub fn hurry(&mut self, now: Duration) -> bool {
        let backing_off = self.failures > 0 && self.due.is_some_and(|due| now < due);
        if self.stopped || backing_off || self.in_flight {
            return false;
        }
        self.due = None;
        true
    }

    /// Whether a 403 stopped the polling.
    pub fn stopped(&self) -> bool {
        self.stopped
    }

    pub fn in_flight(&self) -> bool {
        self.in_flight
    }

    /// Forgets the schedule (an ended session): the next visible tick refreshes at once.
    pub fn reset(&mut self) {
        *self = Self::every(self.interval);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(1);

    #[test]
    fn refreshes_only_while_visible_and_one_at_a_time() {
        let mut jobs = Poller::every(5 * S);
        assert!(!jobs.poll(Duration::ZERO, false), "hidden");
        assert!(jobs.poll(Duration::ZERO, true));
        assert!(!jobs.poll(S, true), "single-flight");
        jobs.succeeded(S);
        assert!(!jobs.poll(5 * S, true));
        assert!(jobs.poll(6 * S, true));
        jobs.succeeded(6 * S);
        // Hidden past its time: nothing is sent until it is visible again.
        assert!(!jobs.poll(20 * S, false));
        assert!(jobs.poll(21 * S, true));
    }

    #[test]
    fn failures_back_off_up_to_five_minutes() {
        let mut poller = Poller::every(5 * S);
        let mut waits = Vec::new();
        for _ in 0..8 {
            poller.poll(Duration::ZERO, true);
            poller.failed(
                Duration::ZERO,
                &RemoteError::Unreachable {
                    message: "x".into(),
                },
            );
            waits.push(poller.due.unwrap_or_default().as_secs());
        }
        assert_eq!(waits, [10, 20, 40, 80, 160, 300, 300, 300]);
        poller.poll(400 * S, true);
        poller.succeeded(400 * S);
        assert_eq!(poller.due, Some(405 * S), "a success resets the backoff");
    }

    #[test]
    fn retry_after_is_honoured() {
        let mut usage = Poller::every(5 * S);
        assert!(usage.poll(Duration::ZERO, true));
        let limited = RemoteError::RateLimited {
            retry_after: Some(30 * S),
        };
        usage.failed(Duration::ZERO, &limited);
        assert!(!usage.poll(29 * S, true), "nothing for 30 seconds");
        assert!(usage.poll(30 * S, true));
    }

    #[test]
    fn hurrying_keeps_the_backoff_the_stop_and_single_flight() {
        let mut tenants = Poller::every(5 * S);
        assert!(tenants.poll(Duration::ZERO, true));
        assert!(!tenants.hurry(S), "in flight");
        tenants.succeeded(S);
        assert!(
            tenants.hurry(2 * S),
            "a success does not hold the next query"
        );
        assert!(tenants.poll(2 * S, true));
        let limited = RemoteError::RateLimited {
            retry_after: Some(30 * S),
        };
        tenants.failed(2 * S, &limited);
        assert!(!tenants.hurry(31 * S));
        assert!(!tenants.poll(31 * S, true), "Retry-After still holds");
        assert!(tenants.hurry(32 * S));
        assert!(tenants.poll(32 * S, true));
        let denied = RemoteError::Forbidden {
            message: "no".into(),
        };
        tenants.failed(32 * S, &denied);
        assert!(!tenants.hurry(900 * S), "a 403 waits for Ctrl+r");
    }

    #[test]
    fn a_denial_stops_polling_until_a_manual_retry() {
        let mut jobs = Poller::every(5 * S);
        jobs.poll(Duration::ZERO, true);
        jobs.failed(
            Duration::ZERO,
            &RemoteError::Forbidden {
                message: "no".into(),
            },
        );
        assert!(jobs.stopped());
        assert!(!jobs.poll(600 * S, true));
        assert!(jobs.retry(600 * S));
        assert!(!jobs.stopped());
        assert!(jobs.poll(600 * S, true));
    }

    #[test]
    fn manual_refreshes_run_at_most_once_a_second() {
        let mut poller = Poller::every(60 * S);
        poller.poll(Duration::ZERO, true);
        poller.succeeded(Duration::ZERO);
        assert!(poller.retry(10 * S));
        assert!(!poller.retry(10 * S + Duration::from_millis(500)));
        assert!(poller.retry(11 * S));
        assert!(poller.poll(11 * S, true));
    }

    #[test]
    fn a_shorter_interval_brings_the_next_refresh_forward() {
        let mut keys = Poller::every(60 * S);
        keys.poll(Duration::ZERO, true);
        keys.succeeded(Duration::ZERO);
        keys.set_interval(10 * S, 5 * S);
        assert!(keys.poll(15 * S, true));
        assert_eq!(keys.interval(), 10 * S);
    }
}
