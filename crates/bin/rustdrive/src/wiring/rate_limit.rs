//! The `RateLimiter` of the anonymous routes.
//!
//! Placeholder until the shared adapter lands (W3-LINKS: a per-node bucket plus a Postgres
//! counter per token, design D-2.6). This one keeps token buckets on this node only, so with
//! several API nodes a client gets up to one budget per node.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::{Clock, RateKey, RateLimiter};
use rustdrive_domain::{Rate, Timestamp, TokenBucket};

/// Buckets kept before idle ones are dropped.
const MAX_BUCKETS: usize = 100_000;
/// A bucket idle this long is full again for every rate in use (all are per minute), so
/// dropping it changes no answer.
const IDLE: Duration = Duration::from_mins(10);

/// The process-wide limiter.
pub fn rate_limiter() -> Arc<dyn RateLimiter> {
    Arc::new(LocalRateLimiter::new(Arc::new(SystemClock)))
}

/// Token buckets in this process's memory.
#[derive(Debug)]
pub struct LocalRateLimiter {
    clock: Arc<dyn Clock>,
    buckets: Mutex<HashMap<RateKey, (TokenBucket, Timestamp)>>,
}

impl LocalRateLimiter {
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            buckets: Mutex::default(),
        }
    }
}

#[async_trait]
impl RateLimiter for LocalRateLimiter {
    async fn acquire(&self, key: &RateKey, rate: Rate) -> Result<Result<(), Duration>, AppError> {
        let now = self.clock.now();
        let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        if buckets.len() >= MAX_BUCKETS {
            buckets.retain(|_, (_, used)| now - *used < IDLE);
        }
        let (bucket, used) = buckets
            .entry(key.clone())
            .or_insert_with(|| (TokenBucket::new(rate, now), now));
        *used = now;
        Ok(bucket.take(now))
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_application::fakes::FakeClock;

    use super::*;

    #[tokio::test]
    async fn a_burst_is_limited_per_key_and_refills() {
        let clock = Arc::new(FakeClock::default());
        let limiter = LocalRateLimiter::new(clock.clone());
        let rate = Rate::per_minute(2);
        let a = RateKey::new("request.upload.client", "203.0.113.7");
        limiter.require(&a, rate).await.unwrap();
        limiter.require(&a, rate).await.unwrap();
        let err = limiter.require(&a, rate).await.unwrap_err();
        assert_eq!(err.retry_after(), Some(Duration::from_secs(30)));
        let b = RateKey::new("request.upload.client", "203.0.113.8");
        limiter.require(&b, rate).await.unwrap();
        clock.advance(Duration::from_secs(30));
        limiter.require(&a, rate).await.unwrap();
    }
}
