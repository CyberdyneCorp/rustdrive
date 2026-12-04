//! Test doubles for job handlers and singleton tasks (feature `fakes`), shared by this crate's
//! tests and the worker loop's tests in the binary.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::JobId;

use crate::error::AppError;
use crate::fakes::FakeWorld;
use crate::jobs::handler::{JobError, JobHandler};
use crate::jobs::singleton::SingletonTask;
use crate::ports::job_queue::{Claim, Job, KindLimit, NewJob};
use crate::ports::singleton_lock::SingletonGuard;
use crate::ports::{Clock, IdGen};
use crate::uow::UnitOfWork;

/// Counts runs, tracks how many run at once, and succeeds or fails as configured. With a
/// `delay`, each run sleeps (on tokio's clock) so overlapping runs can be observed.
#[derive(Debug)]
pub struct RecordingHandler {
    kind: String,
    outcome: Result<(), JobError>,
    delay: Duration,
    runs: AtomicUsize,
    running: AtomicUsize,
    peak: AtomicUsize,
}

impl RecordingHandler {
    pub fn new(kind: &str) -> Self {
        Self::with_outcome(kind, Ok(()))
    }

    pub fn failing(kind: &str, error: JobError) -> Self {
        Self::with_outcome(kind, Err(error))
    }

    fn with_outcome(kind: &str, outcome: Result<(), JobError>) -> Self {
        Self {
            kind: kind.to_owned(),
            outcome,
            delay: Duration::ZERO,
            runs: AtomicUsize::new(0),
            running: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
        }
    }

    #[must_use]
    pub fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    /// Started runs.
    pub fn runs(&self) -> usize {
        self.runs.load(Ordering::SeqCst)
    }

    /// The most runs that overlapped.
    pub fn peak(&self) -> usize {
        self.peak.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl JobHandler for RecordingHandler {
    fn kind(&self) -> &str {
        &self.kind
    }

    async fn run(&self, _job: &Job) -> Result<(), JobError> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        self.running.fetch_sub(1, Ordering::SeqCst);
        self.outcome.clone()
    }
}

/// A singleton task that counts its ticks.
#[derive(Debug)]
pub struct CountingTask {
    name: String,
    fail: bool,
    ticks: AtomicUsize,
}

impl CountingTask {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            fail: false,
            ticks: AtomicUsize::new(0),
        }
    }

    pub fn failing(name: &str) -> Self {
        Self {
            fail: true,
            ..Self::new(name)
        }
    }

    pub fn ticks(&self) -> usize {
        self.ticks.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl SingletonTask for CountingTask {
    fn name(&self) -> &str {
        &self.name
    }

    fn interval(&self) -> Duration {
        Duration::from_millis(10)
    }

    async fn tick(&self, _guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        self.ticks.fetch_add(1, Ordering::SeqCst);
        if self.fail {
            return Err(AppError::unavailable("tick failed"));
        }
        Ok(())
    }
}

/// A singleton task that does nothing.
#[derive(Debug)]
pub struct NoopTask(pub &'static str);

#[async_trait]
impl SingletonTask for NoopTask {
    fn name(&self) -> &str {
        self.0
    }

    fn interval(&self) -> Duration {
        Duration::from_secs(60)
    }

    async fn tick(&self, _guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        Ok(())
    }
}

/// Enqueues a due job of `kind` in the world's tenant.
pub async fn enqueue(world: &FakeWorld, kind: &str, max_attempts: u32) -> JobId {
    let job = NewJob {
        id: JobId::from_uuid(world.ids.next()),
        tenant: world.tenant(),
        kind: kind.to_owned(),
        payload: serde_json::json!({}),
        run_at: world.clock.now(),
        max_attempts,
        dedup_key: None,
    };
    let mut tx = world.uow.begin().await.unwrap_or_else(|e| panic!("{e:?}"));
    let id = tx
        .jobs()
        .enqueue(&job)
        .await
        .unwrap_or_else(|e| panic!("{e:?}"));
    tx.commit().await.unwrap_or_else(|e| panic!("{e:?}"));
    id
}

/// A job of `kind` in the dead-letter state, after one failed attempt.
pub async fn dead_job(world: &FakeWorld, kind: &str) -> JobId {
    let id = enqueue(world, kind, 1).await;
    let now = world.clock.now();
    let kinds = [KindLimit {
        kind: kind.to_owned(),
        max_running: 1,
        max_attempts: 1,
    }];
    let claim = Claim {
        worker: "w",
        kinds: &kinds,
        now,
        lease_until: now + Duration::from_secs(60),
    };
    let mut tx = world.uow.begin().await.unwrap_or_else(|e| panic!("{e:?}"));
    let job = tx
        .jobs()
        .claim(&claim)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("job {id} not claimable"));
    tx.jobs()
        .fail(job.key(), "w", "boom", None, now)
        .await
        .unwrap_or_else(|e| panic!("{e:?}"));
    tx.commit().await.unwrap_or_else(|e| panic!("{e:?}"));
    id
}
