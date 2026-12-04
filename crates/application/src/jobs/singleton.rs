//! Periodic tasks that run on exactly one worker node at a time (task 9.2): trash purge,
//! upload expiry, the audit chain writer, checkpoints.
//!
//! Every worker node runs a [`SingletonRunner`] per registered task and calls
//! [`SingletonRunner::step`] every [`SingletonTask::interval`]. The node that wins the task's
//! [`SingletonLock`] keeps it and runs a tick per step; the others stay on standby and take
//! over at their next step once the holder releases the lock or its session dies.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use crate::error::AppError;
use crate::ports::SingletonLock;
use crate::ports::singleton_lock::SingletonGuard;

#[async_trait]
pub trait SingletonTask: Send + Sync + fmt::Debug {
    /// The lock name, unique per task, e.g. `trash.purge`.
    fn name(&self) -> &str;

    /// Pause between two ticks.
    fn interval(&self) -> Duration;

    /// One pass of work. A long pass checks `guard.still_held()` at safe points and stops
    /// once it returns `false`.
    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError>;
}

/// What a step did on this node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// This node holds the lock and ran a tick.
    Ran,
    /// Another node holds the lock.
    Standby,
}

/// One node's handle on one singleton task.
#[derive(Debug)]
pub struct SingletonRunner {
    lock: Arc<dyn SingletonLock>,
    task: Arc<dyn SingletonTask>,
    guard: Option<Box<dyn SingletonGuard>>,
}

impl SingletonRunner {
    pub fn new(lock: Arc<dyn SingletonLock>, task: Arc<dyn SingletonTask>) -> Self {
        Self {
            lock,
            task,
            guard: None,
        }
    }

    pub fn task(&self) -> &Arc<dyn SingletonTask> {
        &self.task
    }

    /// Whether this node held the lock at its last step.
    pub fn is_active(&self) -> bool {
        self.guard.is_some()
    }

    /// Takes or keeps the lock and, if held, runs one tick. A failed tick keeps the lock: the
    /// next step retries on this node.
    pub async fn step(&mut self) -> Result<Step, AppError> {
        let task = self.task.clone();
        let Some(guard) = self.held().await? else {
            return Ok(Step::Standby);
        };
        task.tick(guard.as_mut()).await?;
        Ok(Step::Ran)
    }

    /// The guard, after checking it is still valid or trying to take the lock.
    async fn held(&mut self) -> Result<Option<&mut Box<dyn SingletonGuard>>, AppError> {
        if let Some(guard) = self.guard.as_mut()
            && !guard.still_held().await
        {
            self.guard = None;
        }
        if self.guard.is_none() {
            self.guard = self.lock.try_acquire(self.task.name()).await?;
        }
        Ok(self.guard.as_mut())
    }

    /// Gives the lock up, so another node can take over at once (on shutdown).
    pub async fn release(&mut self) -> Result<(), AppError> {
        match self.guard.take() {
            Some(guard) => guard.release().await,
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::FakeSingletonLock;
    use crate::jobs::testing::CountingTask;

    #[tokio::test]
    async fn two_nodes_run_the_task_on_one_only_until_it_hands_over() {
        let lock = Arc::new(FakeSingletonLock::default());
        let task = Arc::new(CountingTask::new("trash.purge"));
        let mut a = SingletonRunner::new(lock.clone(), task.clone());
        let mut b = SingletonRunner::new(lock.clone(), task.clone());

        for _ in 0..3 {
            assert_eq!(a.step().await.unwrap(), Step::Ran);
            assert_eq!(b.step().await.unwrap(), Step::Standby);
        }
        assert_eq!(task.ticks(), 3);
        assert!(a.is_active() && !b.is_active());

        a.release().await.unwrap();
        assert_eq!(b.step().await.unwrap(), Step::Ran);
        assert_eq!(a.step().await.unwrap(), Step::Standby);
        assert_eq!(task.ticks(), 4);
    }

    #[tokio::test]
    async fn a_failing_tick_keeps_the_lock() {
        let lock = Arc::new(FakeSingletonLock::default());
        let task = Arc::new(CountingTask::failing("audit.writer"));
        let mut a = SingletonRunner::new(lock.clone(), task.clone());
        let mut b = SingletonRunner::new(lock, task.clone());

        assert!(a.step().await.is_err());
        assert!(a.is_active());
        assert_eq!(b.step().await.unwrap(), Step::Standby);
    }
}
