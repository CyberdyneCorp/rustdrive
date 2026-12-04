//! The outbox prune (`rebac.outbox_prune`): a singleton that deletes delivered and cancelled
//! outbox entries once they are a week old, a page per transaction. Pending entries wait for
//! delivery and failed ones for an operator, so both stay.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::singleton_lock::SingletonGuard;
use crate::uow::UnitOfWork;

/// Deletes settled outbox entries by age.
#[derive(Debug)]
pub struct OutboxPrune {
    uow: Arc<dyn UnitOfWork>,
}

impl OutboxPrune {
    /// The singleton's lock name.
    pub const NAME: &'static str = "rebac.outbox_prune";
    /// Pause between two passes.
    pub const INTERVAL: Duration = Duration::from_hours(1);
    /// How long a delivered or cancelled entry is kept (a compensation reads the entries of
    /// its own request, seconds old; the rest is for operators looking at recent history).
    pub const RETENTION: Duration = Duration::from_hours(7 * 24);
    /// Entries deleted per transaction.
    pub const PAGE: u32 = 1000;

    pub fn new(uow: Arc<dyn UnitOfWork>) -> Self {
        Self { uow }
    }

    async fn page(&self) -> Result<u64, AppError> {
        let mut tx = self.uow.begin().await?;
        let deleted = tx.outbox().prune(Self::RETENTION, Self::PAGE).await?;
        tx.commit().await?;
        Ok(deleted)
    }
}

#[async_trait]
impl SingletonTask for OutboxPrune {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn interval(&self) -> Duration {
        Self::INTERVAL
    }

    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        while self.page().await? == u64::from(Self::PAGE) && guard.still_held().await {}
        Ok(())
    }
}
