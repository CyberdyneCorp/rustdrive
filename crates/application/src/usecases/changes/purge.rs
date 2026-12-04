//! Event retention: the `changes.purge` singleton deletes events past the retention window.
//!
//! Change-feed cursors expire `retention` after their position's time
//! ([`super::FeedPosition::at`]), not after they were handed out, and are checked against the
//! retention in force when they come back. An event's time is its transaction's start, so an
//! event after a position can be a little older than the position. The purge therefore keeps
//! events for [`GRACE`] beyond the window: a cursor that has not expired never resumes past a
//! purged event.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::Clock;
use crate::ports::singleton_lock::SingletonGuard;
use crate::uow::UnitOfWork;

/// Extra time events are kept beyond the retention window (see the module docs).
pub const GRACE: Duration = Duration::from_hours(24);
/// Events deleted per transaction.
pub const BATCH: u32 = 1000;

/// Deletes expired events in batches, stopping at a safe point if the lock is lost.
pub struct EventPurge {
    uow: Arc<dyn UnitOfWork>,
    clock: Arc<dyn Clock>,
    retention: Duration,
}

impl fmt::Debug for EventPurge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventPurge")
            .field("retention", &self.retention)
            .finish_non_exhaustive()
    }
}

impl EventPurge {
    /// `retention` is `Settings::event_retention`.
    pub fn new(uow: Arc<dyn UnitOfWork>, clock: Arc<dyn Clock>, retention: Duration) -> Self {
        Self {
            uow,
            clock,
            retention,
        }
    }

    /// One batch; returns how many events it deleted.
    async fn purge_batch(&self) -> Result<u64, AppError> {
        let before = self.clock.now() - self.retention - GRACE;
        let mut tx = self.uow.begin().await?;
        let deleted = tx.event_reader().purge_before(before, BATCH).await?;
        tx.commit().await?;
        Ok(deleted)
    }
}

#[async_trait]
impl SingletonTask for EventPurge {
    fn name(&self) -> &'static str {
        "changes.purge"
    }

    fn interval(&self) -> Duration {
        Duration::from_mins(10)
    }

    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        while self.purge_batch().await? == u64::from(BATCH) {
            if !guard.still_held().await {
                break;
            }
        }
        Ok(())
    }
}
