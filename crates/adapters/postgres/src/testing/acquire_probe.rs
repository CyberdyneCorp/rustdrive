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

use crate::db::pool_options;
use crate::error::redact;
use crate::{Database, DbError, DbSettings};

/// How many connections a counted pool has handed out since it was built: new ones it opened
/// (`after_connect`) and idle ones it reused (`before_acquire`).
#[derive(Debug, Clone, Default)]
pub struct AcquireCounter(Arc<Counts>);

#[derive(Debug, Default)]
struct Counts {
    opened: AtomicU64,
    reused: AtomicU64,
}

/// Opened and reused acquisitions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Acquisitions {
    pub opened: u64,
    pub reused: u64,
}

impl Acquisitions {
    /// Every connection handed out.
    pub fn total(self) -> u64 {
        self.opened + self.reused
    }
}

impl AcquireCounter {
    /// Acquisitions so far.
    pub fn counts(&self) -> Acquisitions {
        Acquisitions {
            opened: self.0.opened.load(Ordering::SeqCst),
            reused: self.0.reused.load(Ordering::SeqCst),
        }
    }

    /// Acquisitions so far, opened and reused together.
    pub fn total(&self) -> u64 {
        self.counts().total()
    }

    /// Starts counting from now.
    pub fn window(&self) -> AcquireWindow {
        AcquireWindow {
            counter: self.clone(),
            start: self.counts(),
        }
    }
}

/// The acquisitions of one counted pool since [`AcquireCounter::window`].
#[derive(Debug, Clone)]
pub struct AcquireWindow {
    counter: AcquireCounter,
    start: Acquisitions,
}

impl AcquireWindow {
    /// Opened and reused connections since the window opened.
    pub fn counts(&self) -> Acquisitions {
        let now = self.counter.counts();
        Acquisitions {
            opened: now.opened - self.start.opened,
            reused: now.reused - self.start.reused,
        }
    }

    /// Connections handed out since the window opened.
    pub fn acquired(&self) -> u64 {
        self.counts().total()
    }
}

impl Database {
    /// Like [`Database::connect_lazy`] (the same pool options, connect checks included), but
    /// every connection the pool hands out is counted by the returned counter.
    pub fn connect_lazy_counted(settings: &DbSettings) -> Result<(Self, AcquireCounter), DbError> {
        let counter = AcquireCounter::default();
        let (reused, opened) = (counter.0.clone(), counter.0.clone());
        let on_connect = Arc::new(move || {
            opened.opened.fetch_add(1, Ordering::SeqCst);
        });
        let pool = pool_options(settings, None, Some(on_connect))
            .before_acquire(move |_, _| {
                reused.reused.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(true) })
            })
            .connect_lazy(&settings.url)
            .map_err(|e| DbError::Connect(redact(&e)))?;
        Ok((Self::from_pool(pool), counter))
    }
}
