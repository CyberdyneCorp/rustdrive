//! The operator answers' cache (tui-console K7): each answer is kept for `operator.cache_seconds`
//! per query, and concurrent identical queries share one load (single flight), so several open
//! consoles cost one shard fan-out per period.
//!
//! An answer's time to live starts when its load completes, so an answer that took as long as
//! the TTL (a shard at its timeout) is still reused for a whole period. A failed load is not
//! cached: the next caller (or a caller that waited on it) loads again. Expired entries, and
//! entries left by failed loads, are dropped whenever an entry is looked up, which bounds the
//! map by the distinct queries of one period.

use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::OnceCell;
use tokio::time::Instant;

use crate::error::AppError;

type Answer = Arc<dyn Any + Send + Sync>;

struct Entry {
    born: Instant,
    /// The answer and when its load completed.
    cell: OnceCell<(Instant, Answer)>,
}

impl Entry {
    /// An answer younger than `ttl`, or a load started less than `ttl` ago (still running, or
    /// failed and left behind).
    fn live(&self, now: Instant, ttl: Duration) -> bool {
        let since = self.cell.get().map_or(self.born, |(ready, _)| *ready);
        now.duration_since(since) < ttl
    }
}

#[derive(Default)]
struct Entries(Mutex<HashMap<String, Arc<Entry>>>);

/// Answers by query key; a zero time to live disables caching.
#[derive(Clone)]
pub struct AnswerCache {
    ttl: Duration,
    entries: Arc<Entries>,
}

impl fmt::Debug for AnswerCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnswerCache")
            .field("ttl", &self.ttl)
            .finish_non_exhaustive()
    }
}

impl AnswerCache {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: Arc::default(),
        }
    }

    /// No caching: every call loads (the operator commands).
    pub fn disabled() -> Self {
        Self::new(Duration::ZERO)
    }

    /// The answer cached under `key`, or `load`'s, which is cached when it succeeds. Callers
    /// arriving while a load of `key` runs wait for it instead of loading again. Every caller of
    /// one key must ask for the same type `T`: the key names the query.
    pub async fn get_or_load<T, F>(&self, key: String, load: F) -> Result<T, AppError>
    where
        T: Clone + Send + Sync + 'static,
        F: Future<Output = Result<T, AppError>>,
    {
        if self.ttl.is_zero() {
            return load.await;
        }
        let entry = self.entry(key);
        let (_, answer) = entry
            .cell
            .get_or_try_init(|| async {
                load.await.map(|v| (Instant::now(), Arc::new(v) as Answer))
            })
            .await?;
        answer
            .downcast_ref::<T>()
            .cloned()
            .ok_or_else(|| AppError::internal("two operator queries share a cache key"))
    }

    /// The live entry of `key`, created when there is none, after dropping expired ones.
    fn entry(&self, key: String) -> Arc<Entry> {
        let now = Instant::now();
        let mut entries = self
            .entries
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        entries.retain(|_, e| e.live(now, self.ttl));
        entries
            .entry(key)
            .or_insert_with(|| {
                Arc::new(Entry {
                    born: now,
                    cell: OnceCell::new(),
                })
            })
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    async fn counted(calls: &AtomicUsize, value: u32) -> Result<u32, AppError> {
        calls.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(100)).await;
        Ok(value)
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_identical_queries_load_once() {
        let cache = AnswerCache::new(Duration::from_secs(5));
        let calls = AtomicUsize::new(0);
        let (a, b) = tokio::join!(
            cache.get_or_load("q".into(), counted(&calls, 1)),
            cache.get_or_load("q".into(), counted(&calls, 2)),
        );
        assert_eq!((a.unwrap(), b.unwrap()), (1, 1));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn answers_expire_and_keys_are_separate() {
        let cache = AnswerCache::new(Duration::from_secs(5));
        let calls = AtomicUsize::new(0);
        assert_eq!(
            cache
                .get_or_load("q".into(), counted(&calls, 1))
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            cache
                .get_or_load("q".into(), counted(&calls, 2))
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            cache
                .get_or_load("r".into(), counted(&calls, 3))
                .await
                .unwrap(),
            3
        );
        tokio::time::advance(Duration::from_secs(6)).await;
        assert_eq!(
            cache
                .get_or_load("q".into(), counted(&calls, 4))
                .await
                .unwrap(),
            4
        );
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    /// Regression: the time to live counted from the load's start, so an answer that took the
    /// whole TTL (a hanging shard at its 5 s timeout) expired as it arrived.
    #[tokio::test(start_paused = true)]
    async fn a_slow_answer_lives_a_whole_period_after_it_arrives() {
        let cache = AnswerCache::new(Duration::from_secs(5));
        let calls = AtomicUsize::new(0);
        let slow = async {
            calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok(1_u32)
        };
        assert_eq!(cache.get_or_load("q".into(), slow).await.unwrap(), 1);
        tokio::time::advance(Duration::from_secs(4)).await;
        let again = cache.get_or_load("q".into(), counted(&calls, 2)).await;
        assert_eq!(again.unwrap(), 1, "4 s after it arrived");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failure_is_not_cached() {
        let cache = AnswerCache::new(Duration::from_secs(5));
        let failed: Result<u32, _> = cache
            .get_or_load("q".into(), async { Err(AppError::unavailable("down")) })
            .await;
        assert!(failed.is_err());
        let calls = AtomicUsize::new(0);
        assert_eq!(
            cache
                .get_or_load("q".into(), counted(&calls, 7))
                .await
                .unwrap(),
            7
        );
    }

    #[tokio::test]
    async fn a_disabled_cache_always_loads() {
        let cache = AnswerCache::disabled();
        let calls = AtomicUsize::new(0);
        cache
            .get_or_load("q".into(), counted(&calls, 1))
            .await
            .unwrap();
        cache
            .get_or_load("q".into(), counted(&calls, 1))
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
