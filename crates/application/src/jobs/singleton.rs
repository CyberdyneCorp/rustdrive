//! Periodic tasks that run on exactly one worker node at a time (task 9.2): trash purge,
//! upload expiry, the audit chain writer, checkpoints.
//!
//! Every worker node runs a [`SingletonRunner`] per registered task, calls
//! [`SingletonRunner::step`] and then waits [`SingletonRunner::pause`] before the next step.
//! The node that wins the task's [`SingletonLock`] keeps it and runs a tick every
//! [`SingletonTask::interval`]; the others stay on standby.
//!
//! Takeover within 30 s whatever the interval (phase 7, S3a): a standby node retries the lock
//! every [`SINGLETON_STANDBY_POLL`], and the holder re-checks that it still holds the lock at
//! the same pace between ticks. A 15-minute task is therefore taken over at most one poll
//! after its holder releases the lock or loses its database session.
//!
//! `rustdrive_singleton_held{task}` follows the lock itself, not the steps: it reads 1 from the
//! moment this node takes the lock (before its first tick runs) and 0 from the moment the node
//! releases it or a `still_held` check finds it lost, even in the middle of a long tick. A
//! runner of one shard's singleton adds that `shard` label (phase 8, T22).

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::shard::ShardId;
use tokio::time::Instant;

use crate::error::AppError;
use crate::jobs::metrics::record_singleton_held;
use crate::ports::SingletonLock;
use crate::ports::singleton_lock::SingletonGuard;

/// How often a standby node retries the lock and the holder re-checks it between ticks.
pub const SINGLETON_STANDBY_POLL: Duration = Duration::from_secs(10);

#[async_trait]
pub trait SingletonTask: Send + Sync + fmt::Debug {
    /// The lock name, unique per task, e.g. `trash.purge`.
    fn name(&self) -> &str;

    /// Pause between two ticks.
    fn interval(&self) -> Duration;

    /// One pass of work. A long pass checks `guard.still_held()` at safe points and stops
    /// once it returns `false`.
    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError>;

    /// Called when this node takes the lock (`true`, before its first tick) and when it gives
    /// it up or finds it lost (`false`). A task that exports per-holder state, such as a gauge
    /// only the holder updates, resets it here so a former holder stops reporting it.
    fn lock_changed(&self, _held: bool) {}
}

/// What a step did on this node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// This node holds the lock and ran a tick.
    Ran,
    /// This node still holds the lock; its next tick is not due yet.
    Held,
    /// Another node holds the lock.
    Standby,
}

/// One node's handle on one singleton task.
#[derive(Debug)]
pub struct SingletonRunner {
    lock: Arc<dyn SingletonLock>,
    task: Arc<dyn SingletonTask>,
    guard: Option<Box<dyn SingletonGuard>>,
    poll: Duration,
    /// When the holder's next tick is due; `None` until the first tick after taking the lock.
    next_tick: Option<Instant>,
    /// The shard whose lock this is, as the held gauge's `shard` label.
    shard: Option<ShardId>,
}

impl SingletonRunner {
    pub fn new(lock: Arc<dyn SingletonLock>, task: Arc<dyn SingletonTask>) -> Self {
        Self {
            lock,
            task,
            guard: None,
            poll: SINGLETON_STANDBY_POLL,
            next_tick: None,
            shard: None,
        }
    }

    /// Reports the held gauge with `shard`, the shard whose lock this is; `None` keeps it
    /// unlabelled (an installation-wide singleton on the catalog's lock).
    #[must_use]
    pub fn with_shard(mut self, shard: Option<ShardId>) -> Self {
        self.shard = shard;
        self
    }

    /// Replaces [`SINGLETON_STANDBY_POLL`] (tests).
    #[must_use]
    pub fn with_standby_poll(mut self, poll: Duration) -> Self {
        self.poll = poll;
        self
    }

    pub fn task(&self) -> &Arc<dyn SingletonTask> {
        &self.task
    }

    /// Whether this node held the lock at its last step.
    pub fn is_active(&self) -> bool {
        self.guard.is_some()
    }

    /// Takes or keeps the lock and, if held and the tick is due, runs one tick. A node runs
    /// its first tick as soon as it takes the lock. A failed tick keeps the lock: the next
    /// tick retries on this node after the interval.
    pub async fn step(&mut self) -> Result<Step, AppError> {
        self.refresh().await?;
        let Some(guard) = self.guard.as_mut() else {
            return Ok(Step::Standby);
        };
        if self.next_tick.is_some_and(|due| Instant::now() < due) {
            return Ok(Step::Held);
        }
        let ticked = self.task.tick(guard.as_mut()).await;
        self.next_tick = Some(Instant::now() + self.task.interval());
        ticked.map(|()| Step::Ran)
    }

    /// How long to wait before the next step: one standby poll, or less when this node holds
    /// the lock and its next tick is due sooner.
    pub fn pause(&self) -> Duration {
        match (&self.guard, self.next_tick) {
            (Some(_), Some(due)) => due.saturating_duration_since(Instant::now()).min(self.poll),
            _ => self.poll,
        }
    }

    /// Drops a guard that is no longer valid, then tries to take the lock if none is held.
    async fn refresh(&mut self) -> Result<(), AppError> {
        if let Some(guard) = self.guard.as_mut()
            && !guard.still_held().await
        {
            self.guard = None;
            self.task.lock_changed(false);
        }
        if self.guard.is_none() {
            self.next_tick = None;
            let name = self.task.name();
            let acquired = self.lock.try_acquire(name).await;
            let shard = self.shard.as_ref();
            record_singleton_held(name, shard, matches!(acquired, Ok(Some(_))));
            self.guard = acquired?.map(|inner| Gauged::wrap(name, shard, inner));
            if self.guard.is_some() {
                self.task.lock_changed(true);
            }
        }
        Ok(())
    }

    /// Gives the lock up, so another node can take over at once (on shutdown).
    pub async fn release(&mut self) -> Result<(), AppError> {
        self.next_tick = None;
        record_singleton_held(self.task.name(), self.shard.as_ref(), false);
        match self.guard.take() {
            Some(guard) => {
                self.task.lock_changed(false);
                guard.release().await
            }
            None => Ok(()),
        }
    }
}

/// A held guard that drops `rustdrive_singleton_held{task}` to 0 as soon as a check finds the
/// lock lost, so a holder stuck in a long tick stops counting as the holder at once.
#[derive(Debug)]
struct Gauged {
    task: String,
    shard: Option<ShardId>,
    inner: Box<dyn SingletonGuard>,
}

impl Gauged {
    fn wrap(
        task: &str,
        shard: Option<&ShardId>,
        inner: Box<dyn SingletonGuard>,
    ) -> Box<dyn SingletonGuard> {
        Box::new(Self {
            task: task.to_owned(),
            shard: shard.cloned(),
            inner,
        })
    }
}

#[async_trait]
impl SingletonGuard for Gauged {
    async fn still_held(&mut self) -> bool {
        let held = self.inner.still_held().await;
        if !held {
            record_singleton_held(&self.task, self.shard.as_ref(), false);
        }
        held
    }

    async fn release(self: Box<Self>) -> Result<(), AppError> {
        record_singleton_held(&self.task, self.shard.as_ref(), false);
        self.inner.release().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::FakeSingletonLock;
    use crate::jobs::testing::CountingTask;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const TICK: Duration = Duration::from_millis(10);

    #[tokio::test(start_paused = true)]
    async fn two_nodes_run_the_task_on_one_only_until_it_hands_over() {
        let lock = Arc::new(FakeSingletonLock::default());
        let task = Arc::new(CountingTask::new("trash.purge"));
        let mut a = SingletonRunner::new(lock.clone(), task.clone());
        let mut b = SingletonRunner::new(lock.clone(), task.clone());

        for _ in 0..3 {
            assert_eq!(a.step().await.unwrap(), Step::Ran);
            assert_eq!(b.step().await.unwrap(), Step::Standby);
            tokio::time::advance(TICK).await;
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

    /// A 15-minute task that counts its ticks.
    #[derive(Debug, Default)]
    struct Slow(AtomicUsize);

    #[async_trait]
    impl SingletonTask for Slow {
        fn name(&self) -> &'static str {
            "trash.purge"
        }

        fn interval(&self) -> Duration {
            Duration::from_mins(15)
        }

        async fn tick(&self, _guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_standby_polls_every_ten_seconds_whatever_the_interval() {
        let lock = Arc::new(FakeSingletonLock::default());
        let task = Arc::new(Slow::default());
        let mut a = SingletonRunner::new(lock.clone(), task.clone());
        let mut b = SingletonRunner::new(lock, task.clone());

        assert_eq!(a.step().await.unwrap(), Step::Ran);
        assert_eq!(b.step().await.unwrap(), Step::Standby);
        assert_eq!(a.pause(), SINGLETON_STANDBY_POLL, "the holder re-checks");
        assert_eq!(b.pause(), SINGLETON_STANDBY_POLL, "the standby retries");

        tokio::time::advance(SINGLETON_STANDBY_POLL).await;
        assert_eq!(a.step().await.unwrap(), Step::Held, "no tick before 15 min");
        a.release().await.unwrap();
        tokio::time::advance(b.pause()).await;
        assert_eq!(
            b.step().await.unwrap(),
            Step::Ran,
            "taken over one poll later"
        );
        assert_eq!(task.0.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn the_holder_ticks_once_per_interval_and_waits_less_when_a_tick_is_due() {
        let lock = Arc::new(FakeSingletonLock::default());
        let task = Arc::new(Slow::default());
        let mut a = SingletonRunner::new(lock, task.clone());

        assert_eq!(a.step().await.unwrap(), Step::Ran);
        tokio::time::advance(Duration::from_mins(15) - Duration::from_secs(3)).await;
        assert_eq!(a.step().await.unwrap(), Step::Held);
        assert_eq!(a.pause(), Duration::from_secs(3));
        tokio::time::advance(a.pause()).await;
        assert_eq!(a.step().await.unwrap(), Step::Ran);
        assert_eq!(task.0.load(Ordering::SeqCst), 2);
    }

    /// A lock whose guards report the lock lost once `lost` is set, counting the checks.
    #[derive(Debug, Default)]
    struct Losable {
        inner: FakeSingletonLock,
        lost: Arc<std::sync::atomic::AtomicBool>,
        checks: Arc<AtomicUsize>,
    }

    #[derive(Debug)]
    struct LosableGuard {
        inner: Box<dyn SingletonGuard>,
        lost: Arc<std::sync::atomic::AtomicBool>,
        checks: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl SingletonGuard for LosableGuard {
        async fn still_held(&mut self) -> bool {
            self.checks.fetch_add(1, Ordering::SeqCst);
            !self.lost.load(Ordering::SeqCst) && self.inner.still_held().await
        }

        async fn release(self: Box<Self>) -> Result<(), AppError> {
            self.inner.release().await
        }
    }

    #[async_trait]
    impl SingletonLock for Losable {
        async fn try_acquire(
            &self,
            name: &str,
        ) -> Result<Option<Box<dyn SingletonGuard>>, AppError> {
            if self.lost.swap(false, Ordering::SeqCst) {
                return Ok(None);
            }
            let guard = self.inner.try_acquire(name).await?;
            Ok(guard.map(|inner| {
                Box::new(LosableGuard {
                    inner,
                    lost: self.lost.clone(),
                    checks: self.checks.clone(),
                }) as Box<dyn SingletonGuard>
            }))
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_holder_notices_a_lost_lock_at_its_next_check_and_ticks_at_once_on_retaking_it() {
        let lock = Arc::new(Losable::default());
        let task = Arc::new(Slow::default());
        let mut a = SingletonRunner::new(lock.clone(), task.clone());

        assert_eq!(a.step().await.unwrap(), Step::Ran);
        tokio::time::advance(a.pause()).await;
        assert_eq!(a.step().await.unwrap(), Step::Held);
        assert_eq!(
            lock.checks.load(Ordering::SeqCst),
            1,
            "re-checked between ticks"
        );

        lock.lost.store(true, Ordering::SeqCst);
        tokio::time::advance(a.pause()).await;
        assert_eq!(
            a.step().await.unwrap(),
            Step::Standby,
            "fenced within one poll"
        );
        assert!(!a.is_active());
        assert_eq!(a.pause(), SINGLETON_STANDBY_POLL);

        tokio::time::advance(a.pause()).await;
        assert_eq!(
            a.step().await.unwrap(),
            Step::Ran,
            "a retaken lock ticks without waiting out the interval"
        );
        assert_eq!(task.0.load(Ordering::SeqCst), 2);
    }

    /// A task whose tick waits for the test before and after it checks the lock.
    #[derive(Debug, Default)]
    struct Paused {
        started: tokio::sync::Notify,
        check: tokio::sync::Notify,
        checked: tokio::sync::Notify,
        finish: tokio::sync::Notify,
    }

    #[async_trait]
    impl SingletonTask for Paused {
        fn name(&self) -> &'static str {
            "audit.writer"
        }

        fn interval(&self) -> Duration {
            Duration::from_secs(1)
        }

        async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
            self.started.notify_one();
            self.check.notified().await;
            let held = guard.still_held().await;
            self.checked.notify_one();
            self.finish.notified().await;
            assert!(!held, "the test drops the lock before the check");
            Ok(())
        }
    }

    /// The gauge follows the lock, not the steps: 1 while the first tick after a takeover is
    /// still running, 0 as soon as a check inside a long tick finds the lock lost.
    #[tokio::test]
    async fn the_held_gauge_follows_the_lock_inside_a_long_tick() {
        let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        let _local = metrics::set_default_local_recorder(&recorder);
        let held = || {
            let text = handle.render();
            let series = r#"rustdrive_singleton_held{task="audit.writer"} "#;
            text.lines()
                .find_map(|l| l.strip_prefix(series))
                .map(|v| v.trim().to_owned())
        };
        let lock = Arc::new(Losable::default());
        let task = Arc::new(Paused::default());
        let mut a = SingletonRunner::new(lock.clone(), task.clone());

        let probe = async {
            task.started.notified().await;
            assert_eq!(held().as_deref(), Some("1"), "held during the first tick");
            lock.lost.store(true, Ordering::SeqCst);
            task.check.notify_one();
            task.checked.notified().await;
            assert_eq!(held().as_deref(), Some("0"), "lost before the tick ends");
            task.finish.notify_one();
        };
        let (stepped, ()) = tokio::join!(a.step(), probe);
        assert_eq!(stepped.unwrap(), Step::Ran);
        assert_eq!(held().as_deref(), Some("0"));

        assert_eq!(a.step().await.unwrap(), Step::Standby);
        assert_eq!(held().as_deref(), Some("0"), "standby");
        a.release().await.unwrap();
        assert_eq!(held().as_deref(), Some("0"));
    }

    /// A task that records every `lock_changed` call.
    #[derive(Debug, Default)]
    struct Watching(std::sync::Mutex<Vec<bool>>);

    #[async_trait]
    impl SingletonTask for Watching {
        fn name(&self) -> &'static str {
            "blob.gc"
        }

        fn interval(&self) -> Duration {
            Duration::from_mins(5)
        }

        async fn tick(&self, _guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
            Ok(())
        }

        fn lock_changed(&self, held: bool) {
            self.0.lock().unwrap().push(held);
        }
    }

    #[tokio::test]
    async fn the_task_hears_when_its_node_takes_loses_and_releases_the_lock() {
        let lock = Arc::new(Losable::default());
        let task = Arc::new(Watching::default());
        let mut a = SingletonRunner::new(lock.clone(), task.clone());
        let mut b = SingletonRunner::new(lock.clone(), task.clone());

        assert_eq!(a.step().await.unwrap(), Step::Ran);
        assert_eq!(b.step().await.unwrap(), Step::Standby);
        assert_eq!(*task.0.lock().unwrap(), [true], "a standby hears nothing");
        lock.lost.store(true, Ordering::SeqCst);
        assert_eq!(a.step().await.unwrap(), Step::Standby);
        assert_eq!(a.step().await.unwrap(), Step::Ran);
        a.release().await.unwrap();
        a.release().await.unwrap();

        assert_eq!(*task.0.lock().unwrap(), [true, false, true, false]);
    }

    #[tokio::test]
    async fn the_standby_poll_can_be_shortened() {
        let lock = Arc::new(FakeSingletonLock::default());
        let runner = SingletonRunner::new(lock, Arc::new(Slow::default()))
            .with_standby_poll(Duration::from_millis(20));
        assert_eq!(runner.pause(), Duration::from_millis(20));
    }
}
