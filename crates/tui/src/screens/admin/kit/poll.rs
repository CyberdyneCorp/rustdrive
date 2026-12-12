//! Polite polling of one admin screen (K7): refresh only while the screen is visible, back off
//! ×2 up to 5 minutes on failures and never sooner than the server's `Retry-After`, and stop
//! after a 403 until the user retries. At most one request is in flight: that is the screen's
//! [`super::load::Load`].
//!
//! Time stays out of `update`: after each answer the screen asks for a [`Wait`] command, which
//! the runner sleeps through, then posts `Action::Admin(Action::Poll(screen, generation))`. The
//! root hands that action to the active screen only, so a hidden screen never sees it and its
//! chain ends; showing the screen again starts a new chain (a new generation, so an old timer
//! is ignored).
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
}

impl Poll {
    /// The screen is shown, or the user asked for a refresh: a new chain, polling again even
    /// after a 403. Returns the chain's generation.
    pub fn restart(&mut self) -> u64 {
        self.generation += 1;
        self.stopped = false;
        self.generation
    }

    /// The screen is visible again after a dialog: a new chain, unless a 403 stopped the
    /// polling (only the user restarts it). Returns the chain's generation.
    pub fn resume(&mut self) -> Option<u64> {
        if self.stopped {
            return None;
        }
        self.generation += 1;
        Some(self.generation)
    }

    /// Whether a timer of `generation` that fired on the visible screen is current.
    pub fn due(&self, generation: u64) -> bool {
        generation == self.generation && !self.stopped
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
}
