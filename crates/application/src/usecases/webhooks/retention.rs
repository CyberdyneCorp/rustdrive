//! The `webhooks.retention` singleton (decision C20): deletes deliveries and attempts older
//! than `changes.retention_days`. Their events are past the change feed's retention, so they
//! could not be replayed anyway.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::Clock;
use crate::ports::singleton_lock::SingletonGuard;
use crate::uow::UnitOfWork;

/// Deliveries deleted per transaction.
pub const BATCH: u32 = 1000;

/// Deletes expired deliveries with their attempts in batches, stopping at a safe point if the
/// lock is lost.
pub struct DeliveryRetention {
    uow: Arc<dyn UnitOfWork>,
    clock: Arc<dyn Clock>,
    retention: Duration,
}

impl fmt::Debug for DeliveryRetention {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeliveryRetention")
            .field("retention", &self.retention)
            .finish_non_exhaustive()
    }
}

impl DeliveryRetention {
    pub const NAME: &'static str = "webhooks.retention";

    /// `retention` is `Settings::event_retention` (`changes.retention_days`).
    pub fn new(uow: Arc<dyn UnitOfWork>, clock: Arc<dyn Clock>, retention: Duration) -> Self {
        Self {
            uow,
            clock,
            retention,
        }
    }

    /// One batch; returns how many deliveries it deleted.
    pub async fn purge_batch(&self) -> Result<u64, AppError> {
        let before = self.clock.now() - self.retention;
        let mut tx = self.uow.begin().await?;
        let deleted = tx.webhook_deliveries().delete_before(before, BATCH).await?;
        tx.commit().await?;
        Ok(deleted)
    }
}

#[async_trait]
impl SingletonTask for DeliveryRetention {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn interval(&self) -> Duration {
        Duration::from_hours(1)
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
