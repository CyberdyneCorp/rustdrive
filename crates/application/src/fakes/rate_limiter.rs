use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{Rate, TokenBucket};

use crate::error::AppError;
use crate::ports::{Clock, RateKey, RateLimiter};

/// Token buckets in memory, over the given clock (the fake clock in tests).
#[derive(Debug)]
pub struct FakeRateLimiter {
    clock: Arc<dyn Clock>,
    buckets: Mutex<HashMap<RateKey, TokenBucket>>,
}

impl FakeRateLimiter {
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            buckets: Mutex::default(),
        }
    }
}

impl FakeRateLimiter {
    fn with_bucket<T>(
        &self,
        key: &RateKey,
        rate: Rate,
        f: impl FnOnce(&mut TokenBucket) -> T,
    ) -> T {
        let now = self.clock.now();
        let mut buckets = self
            .buckets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let bucket = buckets
            .entry(key.clone())
            .or_insert_with(|| TokenBucket::new(rate, now));
        f(bucket)
    }
}

#[async_trait]
impl RateLimiter for FakeRateLimiter {
    async fn acquire(&self, key: &RateKey, rate: Rate) -> Result<Result<(), Duration>, AppError> {
        let now = self.clock.now();
        Ok(self.with_bucket(key, rate, |bucket| bucket.take(now)))
    }

    async fn check(&self, key: &RateKey, rate: Rate) -> Result<Result<(), Duration>, AppError> {
        let now = self.clock.now();
        Ok(self.with_bucket(key, rate, |bucket| bucket.peek(now)))
    }

    async fn release(&self, key: &RateKey, rate: Rate) -> Result<(), AppError> {
        let now = self.clock.now();
        self.with_bucket(key, rate, |bucket| bucket.give_back(now));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;
    use crate::fakes::FakeClock;

    #[tokio::test]
    async fn keys_are_limited_separately_and_refill_with_time() {
        let clock = Arc::new(FakeClock::default());
        let limiter = FakeRateLimiter::new(clock.clone());
        let rate = Rate::per_minute(2);
        let a = RateKey::new("link.password", "token-a 10.0.0.1");
        let b = RateKey::new("link.password", "token-a 10.0.0.2");
        limiter.require(&a, rate).await.unwrap();
        limiter.require(&a, rate).await.unwrap();
        let err = limiter.require(&a, rate).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::RateLimited);
        assert_eq!(err.retry_after(), Some(Duration::from_secs(30)));
        limiter.require(&b, rate).await.unwrap();
        clock.advance(Duration::from_secs(30));
        limiter.require(&a, rate).await.unwrap();
    }

    #[tokio::test]
    async fn checking_takes_no_permit() {
        let clock = Arc::new(FakeClock::default());
        let limiter = FakeRateLimiter::new(clock);
        let rate = Rate::per_minute(1);
        let key = RateKey::new("link.password", "k");
        limiter.require_unblocked(&key, rate).await.unwrap();
        limiter.require_unblocked(&key, rate).await.unwrap();
        limiter.require(&key, rate).await.unwrap();
        let err = limiter.require_unblocked(&key, rate).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::RateLimited);
    }

    #[tokio::test]
    async fn a_released_permit_can_be_taken_again() {
        let clock = Arc::new(FakeClock::default());
        let limiter = FakeRateLimiter::new(clock);
        let rate = Rate::per_minute(1);
        let key = RateKey::new("link.password", "k");
        limiter.require(&key, rate).await.unwrap();
        limiter.release(&key, rate).await.unwrap();
        limiter.require(&key, rate).await.unwrap();
        let err = limiter.require(&key, rate).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::RateLimited);
    }
}
