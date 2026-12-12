//! Polite polling of one admin screen (K7): refresh only while the screen is visible, back off
//! ×2 up to 5 minutes on failures and never sooner than the server's `Retry-After`, and stop
//! after a 403 until the user retries. At most one request is in flight: that is the screen's
//! [`super::load::Load`].
//!
//! Time stays out of `update`: after an answer the screen asks for a [`Wait`] command, which
//! the runner sleeps through, then posts `Action::Admin(Action::Poll(screen, generation))`. The
//! root hands that action to the active screen only, so a hidden screen never sees it and its
//! chain ends; showing the screen again starts a new chain (a new generation, so an old timer
//! is ignored).
//!
//! One chain, one timer: [`Poll::arm`] hands out a timer only when none of the current chain is
//! pending, so the answers to loads outside the chain (a new filter, the next page, another
//! selection) never start a second one. While the user has loaded pages past the first, the
//! chain is paused ([`Poll::paused`]): a refresh would replace them with the first page.
//!
//! [`Wait`]: crate::screens::admin::Cmd::Wait

use std::time::Duration;

use crate::remote::RemoteError;

/// The longest wait after failures.
pub const MAX_BACKOFF: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Poll {
    /// The current chain; timers of older chains are ignored.
    pub generation: u64,
    /// Failures in a row.
    pub failures: u32,
    /// The server's `Retry-After` of the last failure.
    pub retry_after: Option<Duration>,
    /// A 403 stopped the polling until the user retries.
    pub stopped: bool,
    /// A timer of the current chain is pending.
    pub armed: bool,
    /// Pages past the first are loaded: no refresh until the first page is loaded again.
    pub paused: bool,
}

impl Poll {
    /// The screen is shown, or the user asked for a refresh: a new chain, polling again even
    /// after a 403. Returns the chain's generation.
    pub fn restart(&mut self) -> u64 {
        self.generation += 1;
        self.stopped = false;
        self.armed = false;
        self.generation
    }

    /// The screen is visible again after a dialog: a new chain, unless a 403 stopped the
    /// polling (only the user restarts it). Returns the chain's generation.
    pub fn resume(&mut self) -> Option<u64> {
        if self.stopped {
            return None;
        }
        self.generation += 1;
        self.armed = false;
        Some(self.generation)
    }

    /// Whether a timer of `generation` that fired on the visible screen should refresh. The
    /// current chain's timer is no longer pending either way.
    pub fn due(&mut self, generation: u64) -> bool {
        if generation != self.generation {
            return false;
        }
        self.armed = false;
        !self.stopped && !self.paused
    }

    /// The next timer of the chain after an answer: its generation and wait, unless one is
    /// already pending, the polling stopped, or it is paused.
    pub fn arm(&mut self, interval: Duration) -> Option<(u64, Duration)> {
        if self.armed || self.paused {
            return None;
        }
        let after = self.wait(interval)?;
        self.armed = true;
        Some((self.generation, after))
    }

    /// Pauses the refresh while pages past the first are loaded (`more`), or resumes it once
    /// the first page alone is shown again.
    pub fn pages(&mut self, more: bool) {
        self.paused = more;
    }

    pub fn succeeded(&mut self) {
        self.failures = 0;
        self.retry_after = None;
    }

    /// Records a failure. A refusal (403) stops the polling.
    pub fn failed(&mut self, error: &RemoteError) {
        self.failures = self.failures.saturating_add(1);
        self.retry_after = match error {
            RemoteError::RateLimited { retry_after } | RemoteError::Unavailable { retry_after } => {
                *retry_after
            }
            _ => None,
        };
        if matches!(error, RemoteError::Forbidden { .. }) {
            self.stopped = true;
        }
    }

    /// How long until the next refresh: `interval`, doubled per failure up to
    /// [`MAX_BACKOFF`], and at least the server's `Retry-After`. `None` once stopped.
    pub fn wait(&self, interval: Duration) -> Option<Duration> {
        if self.stopped {
            return None;
        }
        let factor = 2_u32.saturating_pow(self.failures.min(16));
        let backoff = interval.saturating_mul(factor).min(MAX_BACKOFF);
        Some(backoff.max(self.retry_after.unwrap_or_default()))
    }

    /// Forgets the session: the chain ends.
    pub fn forget(&mut self) {
        *self = Self {
            generation: self.generation + 1,
            ..Self::default()
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIVE: Duration = Duration::from_secs(5);

    #[test]
    fn failures_back_off_up_to_five_minutes() {
        let mut poll = Poll::default();
        assert_eq!(poll.wait(FIVE), Some(FIVE));
        let down = RemoteError::Unreachable {
            message: "x".into(),
        };
        poll.failed(&down);
        assert_eq!(poll.wait(FIVE), Some(Duration::from_secs(10)));
        for _ in 0..10 {
            poll.failed(&down);
        }
        assert_eq!(poll.wait(FIVE), Some(MAX_BACKOFF));
        poll.succeeded();
        assert_eq!(poll.wait(FIVE), Some(FIVE));
    }

    #[test]
    fn retry_after_is_a_floor() {
        let mut poll = Poll::default();
        poll.failed(&RemoteError::RateLimited {
            retry_after: Some(Duration::from_secs(30)),
        });
        assert_eq!(poll.wait(FIVE), Some(Duration::from_secs(30)));
    }

    #[test]
    fn a_refusal_stops_until_restarted() {
        let mut poll = Poll::default();
        let generation = poll.restart();
        poll.failed(&RemoteError::Forbidden {
            message: "no".into(),
        });
        assert!(!poll.due(generation));
        assert_eq!(poll.wait(FIVE), None);
        let next = poll.restart();
        assert!(poll.due(next));
        assert!(!poll.due(generation), "the old chain's timer is ignored");
    }

    #[test]
    fn one_timer_per_chain() {
        let mut poll = Poll::default();
        let generation = poll.restart();
        assert_eq!(poll.arm(FIVE), Some((generation, FIVE)));
        assert_eq!(poll.arm(FIVE), None, "a timer is already pending");
        assert!(poll.due(generation));
        assert_eq!(poll.arm(FIVE), Some((generation, FIVE)), "re-armed once");
        let next = poll.restart();
        assert_eq!(poll.arm(FIVE), Some((next, FIVE)), "a new chain arms anew");
        assert!(
            !poll.due(generation),
            "the old timer does not disarm the new chain"
        );
        assert_eq!(poll.arm(FIVE), None);
    }

    #[test]
    fn later_pages_pause_the_refresh() {
        let mut poll = Poll::default();
        let generation = poll.restart();
        assert!(poll.arm(FIVE).is_some());
        poll.pages(true);
        assert!(!poll.due(generation), "the pending timer refreshes nothing");
        assert_eq!(poll.arm(FIVE), None);
        poll.pages(false);
        assert_eq!(poll.arm(FIVE), Some((generation, FIVE)));
    }
}
