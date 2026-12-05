//! Rate limits on anonymous actions: share-link password attempts (per link and client
//! address, and per link), opens of unknown tokens (per client address) and file-request
//! uploads, design D-2.6.
//!
//! The production adapter (`PgRateLimiter`) counts hits in one fixed window of `rate.per` per
//! key in Postgres, shared by every api node, so up to twice the burst can pass across a
//! window edge. The fake keeps token buckets in memory over the fake clock.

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
    /// wait. A cheap early answer for clients already blocked; it reserves nothing, so a limit
    /// that must hold under concurrent requests takes its permit with [`Self::acquire`].
    async fn check(&self, key: &RateKey, rate: Rate) -> Result<Result<(), Duration>, AppError>;

    /// Gives back a permit [`Self::acquire`] took for `key` at `rate`, for limits on failures
    /// only: the caller takes a permit before the attempt, so concurrent attempts are counted
    /// when they arrive, and gives it back when the attempt succeeds. Giving back more than was
    /// taken leaves the key unlimited, never above its burst.
    async fn release(&self, key: &RateKey, rate: Rate) -> Result<(), AppError>;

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
