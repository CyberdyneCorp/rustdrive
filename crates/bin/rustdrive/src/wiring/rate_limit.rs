//! The `RateLimiter` of the anonymous routes.
//!
//! Placeholder until the shared adapter lands (W3-LINKS: a per-node bucket plus a Postgres
//! counter per token, design D-2.6). This one keeps token buckets on this node only, so with
//! several API nodes a client gets up to one budget per node.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::{Clock, RateKey, RateLimiter};
use rustdrive_domain::{Rate, TokenBucket};

/// Buckets kept at most; past it the least recently used one is dropped, so memory stays
/// bounded however many keys clients make up.
const MAX_BUCKETS: usize = 100_000;

/// The process-wide limiter.
pub fn rate_limiter() -> Arc<dyn RateLimiter> {
    Arc::new(LocalRateLimiter::new(Arc::new(SystemClock), MAX_BUCKETS))
}

/// Token buckets in this process's memory, at most `capacity` of them.
#[derive(Debug)]
pub struct LocalRateLimiter {
    clock: Arc<dyn Clock>,
    capacity: usize,
    buckets: Mutex<Buckets>,
}

/// The buckets with their last use: `order` maps a use sequence number to its key, so the
/// least recently used key is its first entry. Every operation is O(log n).
#[derive(Debug, Default)]
struct Buckets {
    by_key: HashMap<RateKey, (TokenBucket, u64)>,
    order: BTreeMap<u64, RateKey>,
    next: u64,
}

impl Buckets {
    /// The bucket of `key`, marked as just used; a new key first makes room by dropping the
    /// least recently used buckets.
    fn touch(
        &mut self,
        key: &RateKey,
        capacity: usize,
        new: impl FnOnce() -> TokenBucket,
    ) -> &mut TokenBucket {
        let seq = self.next;
        self.next += 1;
        if let Some((_, used)) = self.by_key.get_mut(key) {
            self.order.remove(used);
            *used = seq;
        } else {
            while self.by_key.len() >= capacity.max(1) {
                let Some((_, oldest)) = self.order.pop_first() else {
                    break;
                };
                self.by_key.remove(&oldest);
            }
            self.by_key.insert(key.clone(), (new(), seq));
        }
        self.order.insert(seq, key.clone());
        &mut self
            .by_key
            .get_mut(key)
            .expect("present: found or just inserted")
            .0
    }
}

impl LocalRateLimiter {
    pub fn new(clock: Arc<dyn Clock>, capacity: usize) -> Self {
        Self {
            clock,
            capacity,
            buckets: Mutex::default(),
        }
    }
}

#[async_trait]
impl RateLimiter for LocalRateLimiter {
    async fn acquire(&self, key: &RateKey, rate: Rate) -> Result<Result<(), Duration>, AppError> {
        let now = self.clock.now();
        let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        let bucket = buckets.touch(key, self.capacity, || TokenBucket::new(rate, now));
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
        let limiter = LocalRateLimiter::new(clock.clone(), 16);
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

    #[tokio::test]
    async fn memory_is_bounded_by_dropping_the_least_recently_used_bucket() {
        let clock = Arc::new(FakeClock::default());
        let limiter = LocalRateLimiter::new(clock, 2);
        let rate = Rate::per_minute(1);
        let key = |n: u8| RateKey::new("request.upload.client", format!("198.51.100.{n}"));
        limiter.require(&key(1), rate).await.unwrap();
        limiter.require(&key(2), rate).await.unwrap();
        // Key 1 is used again (and refused), so key 2 is now the oldest.
        limiter.require(&key(1), rate).await.unwrap_err();
        limiter.require(&key(3), rate).await.unwrap();
        // Key 1 kept its spent bucket; key 2 was dropped.
        limiter.require(&key(1), rate).await.unwrap_err();
        let buckets = limiter.buckets.lock().unwrap();
        assert_eq!(buckets.by_key.len(), 2);
        assert_eq!(buckets.order.len(), 2);
        assert!(!buckets.by_key.contains_key(&key(2)));
    }
}
