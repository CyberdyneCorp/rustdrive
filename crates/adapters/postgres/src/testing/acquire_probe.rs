//! The routing probe's instrument (phase 8, decision T24 item 7): a shard pool that counts
//! every connection it hands out.
//!
//! No statement reaches a database without a connection from its pool, so "tenant B's requests
//! acquired nothing from shard `s0`'s pools" proves that none of them ran a statement there,
//! whatever the statement. sqlx calls `before_acquire` only when it reuses an idle connection
//! and `after_connect` only when it opens a new one for an acquisition (the pool keeps no
//! minimum, so it opens none on its own); together they see every acquisition.
//!
//! Long-lived connections (the event bus's `LISTEN`) are acquired once, at start-up: a test
//! opens its [`AcquireWindow`] after them, so only the calls inside the window count.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use sqlx::postgres::PgPoolOptions;

use crate::error::redact;
use crate::{Database, DbError, DbSettings};

/// How many connections a counted pool has handed out since it was built.
#[derive(Debug, Clone, Default)]
pub struct AcquireCounter(Arc<AtomicU64>);

impl AcquireCounter {
    /// Acquisitions so far.
    pub fn total(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }

    /// Starts counting from now.
    pub fn window(&self) -> AcquireWindow {
        AcquireWindow {
            counter: self.clone(),
            start: self.total(),
        }
    }

    fn record(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

/// The acquisitions of one counted pool since [`AcquireCounter::window`].
#[derive(Debug, Clone)]
pub struct AcquireWindow {
    counter: AcquireCounter,
    start: u64,
}

impl AcquireWindow {
    /// Connections handed out since the window opened.
    pub fn acquired(&self) -> u64 {
        self.counter.total() - self.start
    }
}

impl Database {
    /// Like [`Database::connect_lazy`] (same pool size and acquire timeout), but every
    /// connection the pool hands out is counted by the returned counter.
    pub fn connect_lazy_counted(settings: &DbSettings) -> Result<(Self, AcquireCounter), DbError> {
        let counter = AcquireCounter::default();
        let (reused, opened) = (counter.clone(), counter.clone());
        let pool = PgPoolOptions::new()
            .max_connections(settings.max_connections)
            .acquire_timeout(Duration::from_secs(3))
            .before_acquire(move |_, _| {
                reused.record();
                Box::pin(async { Ok(true) })
            })
            .after_connect(move |_, _| {
                opened.record();
                Box::pin(async { Ok(()) })
            })
            .connect_lazy(&settings.url)
            .map_err(|e| DbError::Connect(redact(&e)))?;
        Ok((Self::from_pool(pool), counter))
    }
}
