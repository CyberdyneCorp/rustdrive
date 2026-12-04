//! A token bucket: the rate-limit rule behind password attempts and anonymous uploads.
//!
//! Pure: the caller passes the time, so the same code runs in the per-node limiter and in
//! tests with a fake clock.

use std::time::Duration;

use crate::Timestamp;

/// At most `burst` actions at once, refilled evenly to `burst` per `per`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rate {
    pub burst: u32,
    pub per: Duration,
}

impl Rate {
    pub fn per_minute(burst: u32) -> Self {
        Self {
            burst,
            per: Duration::from_secs(60),
        }
    }

    /// Time to refill one token.
    fn interval(self) -> Duration {
        self.per / self.burst.max(1)
    }
}

/// A bucket's state. Full when created.
#[derive(Debug, Clone, PartialEq)]
pub struct TokenBucket {
    rate: Rate,
    tokens: f64,
    updated: Timestamp,
}

impl TokenBucket {
    pub fn new(rate: Rate, now: Timestamp) -> Self {
        Self {
            rate,
            tokens: f64::from(rate.burst),
            updated: now,
        }
    }

    /// Takes one token, or answers how long until one is available (the `Retry-After`).
    pub fn take(&mut self, now: Timestamp) -> Result<(), Duration> {
        self.refill(now);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            return Ok(());
        }
        let missing = 1.0 - self.tokens;
        Err(self.rate.interval().mul_f64(missing))
    }

    /// Whether a token is available, without taking it; otherwise how long until one is.
    pub fn peek(&mut self, now: Timestamp) -> Result<(), Duration> {
        self.refill(now);
        if self.tokens >= 1.0 {
            return Ok(());
        }
        Err(self.rate.interval().mul_f64(1.0 - self.tokens))
    }

    /// Returns one token taken by [`Self::take`], never above the burst.
    pub fn give_back(&mut self, now: Timestamp) {
        self.refill(now);
        self.tokens = (self.tokens + 1.0).min(f64::from(self.rate.burst));
    }

    fn refill(&mut self, now: Timestamp) {
        let elapsed = (now - self.updated).as_seconds_f64().max(0.0);
        let per_token = self.rate.interval().as_secs_f64();
        let gained = if per_token > 0.0 {
            elapsed / per_token
        } else {
            f64::INFINITY
        };
        self.tokens = (self.tokens + gained).min(f64::from(self.rate.burst));
        if now > self.updated {
            self.updated = now;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_burst_then_one_token_per_interval() {
        let t0 = Timestamp::UNIX_EPOCH;
        let mut bucket = TokenBucket::new(Rate::per_minute(10), t0);
        for _ in 0..10 {
            bucket.take(t0).unwrap();
        }
        let wait = bucket.take(t0).unwrap_err();
        assert_eq!(wait, Duration::from_secs(6));

        let later = t0 + time::Duration::seconds(6);
        bucket.take(later).unwrap();
        assert!(bucket.take(later).is_err());
    }

    #[test]
    fn peeking_takes_nothing() {
        let t0 = Timestamp::UNIX_EPOCH;
        let mut bucket = TokenBucket::new(Rate::per_minute(1), t0);
        bucket.peek(t0).unwrap();
        bucket.peek(t0).unwrap();
        bucket.take(t0).unwrap();
        assert_eq!(bucket.peek(t0), Err(Duration::from_secs(60)));
    }

    #[test]
    fn a_token_given_back_can_be_taken_again_up_to_the_burst() {
        let t0 = Timestamp::UNIX_EPOCH;
        let mut bucket = TokenBucket::new(Rate::per_minute(1), t0);
        bucket.take(t0).unwrap();
        bucket.give_back(t0);
        bucket.give_back(t0);
        bucket.take(t0).unwrap();
        assert!(bucket.take(t0).is_err(), "never above the burst");
    }

    #[test]
    fn a_long_pause_refills_to_the_burst_only() {
        let t0 = Timestamp::UNIX_EPOCH;
        let mut bucket = TokenBucket::new(Rate::per_minute(2), t0);
        bucket.take(t0).unwrap();
        bucket.take(t0).unwrap();
        let later = t0 + time::Duration::hours(1);
        bucket.take(later).unwrap();
        bucket.take(later).unwrap();
        assert!(bucket.take(later).is_err());
    }
}
