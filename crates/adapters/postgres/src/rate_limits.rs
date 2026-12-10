//! `RateLimiter` over the catalog's `rate_limits` (design D-2.6; migration 1152 of the catalog,
//! phase 8 decision T3).
//!
//! The keys are client addresses and link IDs, known before (or without) a tenant, so the
//! windows live in the catalog, which every node of every shard shares. The catalog's table has
//! the definition of the shard's (0420), which shard migration 1210 drops (phase 9, L21); the
//! queries name the table unqualified and the catalog pool's `search_path` resolves it. They are
//! checked at run time, not by `sqlx::query!`, as the rest of the catalog's: the offline query
//! cache is built against a shard database, which has no `rate_limits` since 1210.
//!
//! Each key has one fixed window of `rate.per` holding at most `rate.burst` hits, counted in
//! Postgres so the limit holds across api nodes: the first hit after a window ends starts a new
//! one, and a hit past the limit answers how long until the window ends (the `Retry-After`).
//! A node also remembers which keys it saw blocked and until when, so a client hammering a
//! blocked key is answered from memory without a query; it remembers at most
//! [`MAX_REMEMBERED`] keys, and past that asks Postgres. A refused hit counts too, so a key
//! hammered past its limit stays blocked until its window ends. A permit given back
//! ([`RateLimiter::release`]) removes one hit from the window. Expired windows are deleted by
//! the first hit after [`PRUNE_EVERY`].
//!
//! A fixed window lets up to twice the burst through across a window edge (the end of one
//! window and the start of the next).

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::{RateKey, RateLimiter};
use rustdrive_domain::Rate;
use sqlx::PgPool;

use crate::Database;
use crate::catalog::CatalogDb;
use crate::error::db_err;

/// How often a node deletes expired windows.
const PRUNE_EVERY: Duration = Duration::from_secs(60);
/// Blocked keys a node remembers; past it, expired ones are dropped and new ones not added.
const MAX_REMEMBERED: usize = 10_000;

#[derive(Debug)]
pub struct PgRateLimiter {
    pool: PgPool,
    /// Keys known to be blocked, and until when.
    blocked: Mutex<HashMap<RateKey, Instant>>,
    last_prune: Mutex<Option<Instant>>,
}

impl PgRateLimiter {
    /// The limiter over `catalog`, the catalog every node of the installation reaches.
    pub fn on_catalog(catalog: &CatalogDb) -> Self {
        Self {
            pool: catalog.pool().clone(),
            blocked: Mutex::default(),
            last_prune: Mutex::default(),
        }
    }

    /// The limiter of a single-database installation: the catalog schema inside `db`'s
    /// database ([`CatalogDb::within`]).
    pub fn new(db: &Database) -> Self {
        Self::on_catalog(&CatalogDb::within(db))
    }

    /// The remaining block on `key`, if this node saw it blocked.
    fn known_block(&self, key: &RateKey) -> Option<Duration> {
        let blocked = self.blocked.lock().unwrap_or_else(PoisonError::into_inner);
        let until = *blocked.get(key)?;
        until
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
    }

    /// Remembers that `key` is blocked for `wait` and returns `wait`.
    fn remember(&self, key: &RateKey, wait: Duration) -> Duration {
        let now = Instant::now();
        let mut blocked = self.blocked.lock().unwrap_or_else(PoisonError::into_inner);
        if blocked.len() >= MAX_REMEMBERED {
            blocked.retain(|_, until| *until > now);
        }
        if blocked.len() < MAX_REMEMBERED {
            blocked.insert(key.clone(), now + wait);
        }
        wait
    }

    fn forget(&self, key: &RateKey) {
        let mut blocked = self.blocked.lock().unwrap_or_else(PoisonError::into_inner);
        blocked.remove(key);
    }

    /// Deletes expired windows, at most once per [`PRUNE_EVERY`] on this node.
    async fn prune(&self) -> Result<(), AppError> {
        {
            let mut last = self
                .last_prune
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if last.is_some_and(|at| at.elapsed() < PRUNE_EVERY) {
                return Ok(());
            }
            *last = Some(Instant::now());
        }
        sqlx::query("DELETE FROM rate_limits WHERE window_end <= now()")
            .execute(&self.pool)
            .await
            .map_err(db_err)?;
        Ok(())
    }
}

/// Seconds as Postgres takes them, never below a millisecond.
fn seconds(d: Duration) -> f64 {
    d.as_secs_f64().max(0.001)
}

fn wait(seconds_left: f64) -> Duration {
    Duration::try_from_secs_f64(seconds_left).unwrap_or(Duration::ZERO)
}

#[async_trait]
impl RateLimiter for PgRateLimiter {
    async fn acquire(&self, key: &RateKey, rate: Rate) -> Result<Result<(), Duration>, AppError> {
        if let Some(left) = self.known_block(key) {
            return Ok(Err(left));
        }
        self.prune().await?;
        let (hits, left): (i64, f64) = sqlx::query_as(
            "INSERT INTO rate_limits AS r (action, key, window_end, hits)
               VALUES ($1, $2, now() + make_interval(secs => $3), 1)
               ON CONFLICT (action, key) DO UPDATE SET
                   hits = CASE WHEN r.window_end <= now() THEN 1 ELSE r.hits + 1 END,
                   window_end = CASE WHEN r.window_end <= now()
                                     THEN now() + make_interval(secs => $3)
                                     ELSE r.window_end END
               RETURNING hits, EXTRACT(EPOCH FROM window_end - now())::float8 AS left",
        )
        .bind(key.action)
        .bind(&key.key)
        .bind(seconds(rate.per))
        .fetch_one(&self.pool)
        .await
        .map_err(db_err)?;
        if hits <= i64::from(rate.burst) {
            return Ok(Ok(()));
        }
        Ok(Err(self.remember(key, wait(left))))
    }

    async fn check(&self, key: &RateKey, rate: Rate) -> Result<Result<(), Duration>, AppError> {
        if let Some(left) = self.known_block(key) {
            return Ok(Err(left));
        }
        let window: Option<(i64, f64)> = sqlx::query_as(
            "SELECT hits, EXTRACT(EPOCH FROM window_end - now())::float8 AS left
               FROM rate_limits
               WHERE action = $1 AND key = $2 AND window_end > now()",
        )
        .bind(key.action)
        .bind(&key.key)
        .fetch_optional(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(match window {
            Some((hits, left)) if hits >= i64::from(rate.burst) => {
                Err(self.remember(key, wait(left)))
            }
            _ => Ok(()),
        })
    }

    async fn release(&self, key: &RateKey, _rate: Rate) -> Result<(), AppError> {
        // The last hit of a window deletes it (`hits` stays positive); otherwise one hit less.
        sqlx::query(
            "WITH last AS (
                   DELETE FROM rate_limits
                   WHERE action = $1 AND key = $2 AND hits = 1
               )
               UPDATE rate_limits SET hits = hits - 1
               WHERE action = $1 AND key = $2 AND hits > 1 AND window_end > now()",
        )
        .bind(key.action)
        .bind(&key.key)
        .execute(&self.pool)
        .await
        .map_err(db_err)?;
        self.forget(key);
        Ok(())
    }
}
