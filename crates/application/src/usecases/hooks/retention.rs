//! The `hooks.run_retention` singleton (decision C20): deletes `hook_runs` rows older than
//! `hooks.run_retention_days`, across tenants, in batches, stopping at a safe point when the
//! singleton lock is lost.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::Clock;
use crate::ports::singleton_lock::SingletonGuard;
use crate::uow::UnitOfWork;

/// Runs deleted per transaction.
pub const BATCH: u32 = 1000;

/// The `hooks.run_retention` singleton.
pub struct RunRetention {
    uow: Arc<dyn UnitOfWork>,
    clock: Arc<dyn Clock>,
    retention: Duration,
}

impl fmt::Debug for RunRetention {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunRetention")
            .field("retention", &self.retention)
            .finish_non_exhaustive()
    }
}

impl RunRetention {
    pub const NAME: &'static str = "hooks.run_retention";

    /// `retention` is `HookSettings::run_retention`.
    pub fn new(uow: Arc<dyn UnitOfWork>, clock: Arc<dyn Clock>, retention: Duration) -> Self {
        Self {
            uow,
            clock,
            retention,
        }
    }

    /// One batch; returns how many runs it deleted.
    async fn delete_batch(&self) -> Result<u64, AppError> {
        let before = self.clock.now() - self.retention;
        let mut tx = self.uow.begin().await?;
        let deleted = tx.hook_runs().delete_before(before, BATCH).await?;
        tx.commit().await?;
        Ok(deleted)
    }
}

#[async_trait]
impl SingletonTask for RunRetention {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn interval(&self) -> Duration {
        Duration::from_hours(1)
    }

    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        while self.delete_batch().await? == u64::from(BATCH) {
            if !guard.still_held().await {
                break;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{
        HookComponentId, HookRunId, HookRunRecord, HookTrigger, RunOutcome, TenantId,
    };
    use uuid::Uuid;

    use super::*;
    use crate::fakes::{FakeSingletonLock, FakeWorld};
    use crate::ports::SingletonLock;

    const DAY: Duration = Duration::from_hours(24);

    async fn seed(world: &FakeWorld, n: u128, tenant: TenantId) {
        let run = HookRunRecord {
            id: HookRunId::from_uuid(Uuid::from_u128(n)),
            tenant,
            binding: None,
            component: HookComponentId::from_uuid(Uuid::from_u128(1)),
            trigger: HookTrigger::Test,
            node: None,
            version: None,
            outcome: RunOutcome::Accepted,
            reason: None,
            fuel: 0,
            duration_ms: 0,
            error: None,
            at: world.clock.now(),
        };
        world
            .uow
            .shared_state()
            .lock()
            .await
            .hook_runs
            .runs
            .push(run);
    }

    async fn remaining(world: &FakeWorld) -> Vec<u128> {
        let state = world.uow.state().await;
        let runs = state.hook_runs.runs.iter();
        runs.map(|r| r.id.as_uuid().as_u128()).collect()
    }

    #[tokio::test]
    async fn runs_past_the_retention_are_deleted_in_every_tenant_and_recent_ones_kept() {
        let world = FakeWorld::new();
        seed(&world, 1, world.tenant()).await;
        seed(&world, 2, world.other_tenant()).await;
        world.clock.advance(20 * DAY);
        seed(&world, 3, world.tenant()).await;
        world.clock.advance(11 * DAY);
        let task = RunRetention::new(world.uow.clone(), world.clock.clone(), 30 * DAY);
        let lock = FakeSingletonLock::default();
        let mut guard = lock.try_acquire(task.name()).await.unwrap().unwrap();

        task.tick(guard.as_mut()).await.unwrap();

        assert_eq!(
            remaining(&world).await,
            [3],
            "31 days old are gone, 11 kept"
        );
        assert_eq!(task.name(), "hooks.run_retention");
    }

    #[tokio::test]
    async fn the_sweep_works_in_batches_until_nothing_is_left() {
        let world = FakeWorld::new();
        for n in 0..u128::from(BATCH) + 5 {
            seed(&world, n, world.tenant()).await;
        }
        world.clock.advance(2 * DAY);
        let task = RunRetention::new(world.uow.clone(), world.clock.clone(), DAY);
        let lock = FakeSingletonLock::default();
        let mut guard = lock.try_acquire(task.name()).await.unwrap().unwrap();
        task.tick(guard.as_mut()).await.unwrap();
        assert_eq!(remaining(&world).await, Vec::<u128>::new());
    }
}
