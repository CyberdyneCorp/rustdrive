//! Rate limits on anonymous actions: share-link password attempts (per token and client IP)
//! and file-request uploads (per IP and per token), design D-2.6.
//!
//! The production adapter keeps a token bucket per key on each node plus a Postgres counter
//! per token, so a limit holds across nodes within a small margin. The fake keeps buckets in
//! memory over the fake clock.

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::Rate;

use crate::error::AppError;

/// What is being limited, and for whom.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RateKey {
    /// The action, e.g. `link.password` or `request.upload`.
    pub action: &'static str,
    /// Who: a token hash in hex, a client IP, or both joined.
    pub key: String,
}

impl RateKey {
    pub fn new(action: &'static str, key: impl Into<String>) -> Self {
        Self {
            action,
            key: key.into(),
        }
    }
}

#[async_trait]
pub trait RateLimiter: Send + Sync + fmt::Debug {
    /// Takes one permit for `key` at `rate`, or answers how long to wait (the `Retry-After`).
    async fn acquire(&self, key: &RateKey, rate: Rate) -> Result<Result<(), Duration>, AppError>;

    /// Whether `key` has a permit left at `rate`, without taking it; otherwise how long to
    /// wait. For limits on failures only (wrong link passwords): the caller checks before the
    /// attempt and takes a permit only when the attempt fails, so a blocked client learns
    /// nothing from its next guess.
    async fn check(&self, key: &RateKey, rate: Rate) -> Result<Result<(), Duration>, AppError>;

    /// Takes one permit or fails with 429 `rate_limited` and `Retry-After`.
    async fn require(&self, key: &RateKey, rate: Rate) -> Result<(), AppError> {
        self.acquire(key, rate)
            .await?
            .map_err(AppError::rate_limited)
    }

    /// Fails with 429 `rate_limited` and `Retry-After` when `key` has no permit left, without
    /// taking one.
    async fn require_unblocked(&self, key: &RateKey, rate: Rate) -> Result<(), AppError> {
        self.check(key, rate).await?.map_err(AppError::rate_limited)
    }
}
