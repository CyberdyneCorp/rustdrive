//! A process-wide bound on Argon2id runs (hashing and verifying link passwords).
//!
//! Each run takes about 19 MiB and a blocking thread for tens of milliseconds, and anonymous
//! requests can trigger one, so the number running at once is capped
//! (`links.max_concurrent_password_checks`). Past the cap a request answers 503 `unavailable`
//! with `Retry-After` at once rather than queueing: a flood never holds more than the cap's
//! memory, and the blocking pool stays free for other work.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rustdrive_crypto::{hash_password, verify_password};
use tokio::sync::Semaphore;

use crate::error::AppError;

/// How long a client turned away for a full gate is told to wait.
const RETRY_AFTER: Duration = Duration::from_secs(1);

/// The gate every Argon2id run passes. Clones share it.
#[derive(Clone)]
pub struct PasswordChecks {
    limit: usize,
    permits: Arc<Semaphore>,
    runs: Arc<AtomicU64>,
}

impl PasswordChecks {
    /// At most `limit` runs at once (at least 1).
    pub fn new(limit: usize) -> Self {
        let limit = limit.max(1);
        Self {
            limit,
            permits: Arc::new(Semaphore::new(limit)),
            runs: Arc::default(),
        }
    }

    pub fn limit(&self) -> usize {
        self.limit
    }

    /// Argon2id runs started so far by this gate (and its clones).
    pub fn runs(&self) -> u64 {
        self.runs.load(Ordering::Relaxed)
    }

    /// Whether `password` matches `phc`.
    pub(crate) async fn verify(&self, password: String, phc: String) -> Result<bool, AppError> {
        self.run(move || Ok(verify_password(&password, &phc))).await
    }

    /// The Argon2id PHC string of `password`.
    pub(crate) async fn hash(&self, password: String) -> Result<String, AppError> {
        self.run(move || hash_password(&password).map_err(AppError::internal))
            .await
    }

    /// Runs `f` on the blocking pool while holding a permit, or answers 503 when none is free.
    async fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce() -> Result<T, AppError> + Send + 'static,
    ) -> Result<T, AppError> {
        let permit = Arc::clone(&self.permits).try_acquire_owned().map_err(|_| {
            AppError::unavailable("too many password checks at once; retry shortly")
                .with_retry_after(RETRY_AFTER)
        })?;
        self.runs.fetch_add(1, Ordering::Relaxed);
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            f()
        })
        .await
        .map_err(AppError::internal)?
    }

    /// Holds every free permit until the guard is dropped, so the next run answers 503.
    #[cfg(test)]
    pub(crate) fn saturate(&self) -> tokio::sync::OwnedSemaphorePermit {
        let free = u32::try_from(self.permits.available_permits()).unwrap_or(u32::MAX);
        Arc::clone(&self.permits)
            .try_acquire_many_owned(free)
            .unwrap_or_else(|_| unreachable!("the permits are free"))
    }
}

impl Default for PasswordChecks {
    fn default() -> Self {
        Self::new(8)
    }
}

impl fmt::Debug for PasswordChecks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasswordChecks")
            .field("limit", &self.limit)
            .finish_non_exhaustive()
    }
}

/// Gates compare by their limit: settings stay comparable.
impl PartialEq for PasswordChecks {
    fn eq(&self, other: &Self) -> bool {
        self.limit == other.limit
    }
}

impl Eq for PasswordChecks {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;

    #[tokio::test]
    async fn a_full_gate_turns_runs_away_at_once() {
        let checks = PasswordChecks::new(2);
        let held = checks.saturate();
        let err = checks.verify("pw".into(), "x".into()).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unavailable);
        assert_eq!(err.retry_after(), Some(RETRY_AFTER));
        assert_eq!(checks.runs(), 0);
        drop(held);
        assert!(!checks.verify("pw".into(), "x".into()).await.unwrap());
        assert_eq!(checks.runs(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_runs_never_exceed_the_limit() {
        use std::sync::atomic::AtomicUsize;
        let checks = PasswordChecks::new(2);
        let running = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let tasks: Vec<_> = (0..12)
            .map(|_| {
                let checks = checks.clone();
                let (running, peak) = (running.clone(), peak.clone());
                tokio::spawn(async move {
                    checks
                        .run(move || {
                            let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                            peak.fetch_max(now, Ordering::SeqCst);
                            std::thread::sleep(Duration::from_millis(30));
                            running.fetch_sub(1, Ordering::SeqCst);
                            Ok(())
                        })
                        .await
                })
            })
            .collect();
        let mut turned_away = 0;
        for task in tasks {
            if let Err(err) = task.await.unwrap() {
                assert_eq!(err.code(), ErrorCode::Unavailable);
                turned_away += 1;
            }
        }
        assert!(
            peak.load(Ordering::SeqCst) <= 2,
            "at most the limit at once"
        );
        assert!(
            turned_away > 0,
            "12 runs of 30 ms started together overflow 2 permits"
        );
        assert_eq!(checks.runs(), 12 - turned_away);
        assert_eq!(
            checks.permits.available_permits(),
            2,
            "every permit came back"
        );
    }
}
