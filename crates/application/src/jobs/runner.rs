//! One worker's steps on the queue: claim, heartbeat, run, acknowledge.
//!
//! The binary's worker loop decides *when* to call these (concurrency slots, timers, shutdown);
//! this type decides *what* happens, so the queue semantics are tested against the fakes.
//! Each step is its own short transaction: a claim commits before the handler runs, so the
//! claim's per-kind locks are never held across a job.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_domain::Timestamp;
use rustdrive_domain::shard::ShardId;
use tracing::Instrument;

use crate::error::AppError;
use crate::jobs::backoff::Backoff;
use crate::jobs::handler::JobError;
use crate::jobs::registry::JobRegistry;
use crate::ports::Clock;
use crate::ports::job_queue::{Claim, Job, JobKey, JobState};
use crate::trace_context;
use crate::uow::UnitOfWork;

/// How a worker identifies itself and paces retries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerSettings {
    /// Unique per worker process, e.g. `host:pid`; written to `jobs.locked_by`.
    pub worker_id: String,
    /// How long a claim or heartbeat holds a job.
    pub lease: Duration,
    pub backoff: Backoff,
}

/// What became of a finished attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finished {
    Succeeded,
    /// Failed; queued again for this time.
    Retrying(Timestamp),
    /// Failed for good; waits for an admin requeue.
    Dead,
    /// The lease expired and the job was taken over (or requeued) meanwhile: nothing recorded.
    LeaseLost,
}

#[derive(Debug, Clone)]
pub struct JobRunner {
    uow: Arc<dyn UnitOfWork>,
    clock: Arc<dyn Clock>,
    registry: Arc<JobRegistry>,
    settings: WorkerSettings,
    /// The shard whose queue this runner works (phase 8, T11), as its metrics' `shard` label.
    shard: Option<ShardId>,
}

impl JobRunner {
    pub fn new(
        uow: Arc<dyn UnitOfWork>,
        clock: Arc<dyn Clock>,
        registry: Arc<JobRegistry>,
        settings: WorkerSettings,
    ) -> Self {
        Self {
            uow,
            clock,
            registry,
            settings,
            shard: None,
        }
    }

    /// Works `shard`'s queue: its outcomes, and the singletons run beside it, are reported
    /// with that `shard` label.
    #[must_use]
    pub fn with_shard(mut self, shard: ShardId) -> Self {
        self.shard = Some(shard);
        self
    }

    /// The shard whose queue this runner works, when it was given one.
    pub fn shard(&self) -> Option<&ShardId> {
        self.shard.as_ref()
    }

    pub fn settings(&self) -> &WorkerSettings {
        &self.settings
    }

    pub fn registry(&self) -> &JobRegistry {
        &self.registry
    }

    /// The runner's clock, which also times leases.
    pub fn now(&self) -> Timestamp {
        self.clock.now()
    }

    fn lease_from(&self, now: Timestamp) -> Timestamp {
        now + self.settings.lease
    }

    /// Claims the next due job of a registered kind under its cap; `None` when there is none.
    pub async fn claim(&self) -> Result<Option<Job>, AppError> {
        self.claim_where(|_| true).await
    }

    /// [`Self::claim`] limited to the kinds `admit` accepts (a worker holding some kinds back).
    pub async fn claim_where(
        &self,
        admit: impl Fn(&str) -> bool + Send,
    ) -> Result<Option<Job>, AppError> {
        let mut kinds = self.registry.limits();
        kinds.retain(|limit| admit(&limit.kind));
        if kinds.is_empty() {
            return Ok(None);
        }
        let now = self.clock.now();
        let claim = Claim {
            worker: &self.settings.worker_id,
            kinds: &kinds,
            now,
            lease_until: self.lease_from(now),
        };
        let mut tx = self.uow.begin().await?;
        let job = tx.jobs().claim(&claim).await?;
        tx.commit().await?;
        Ok(job)
    }

    /// Extends the lease; `false` once another worker owns the job (stop working on it).
    pub async fn heartbeat(&self, job: JobKey) -> Result<bool, AppError> {
        let lease = self.lease_from(self.clock.now());
        let mut tx = self.uow.begin().await?;
        let held = tx
            .jobs()
            .heartbeat(job, &self.settings.worker_id, lease)
            .await?;
        tx.commit().await?;
        Ok(held)
    }

    /// Runs the job's handler in a `job` span that continues the trace the job was enqueued
    /// in (phase 7, S13). A kind without a handler fails permanently.
    pub async fn execute(&self, job: &Job) -> Result<(), JobError> {
        self.run_handler(job).instrument(job_span(job)).await
    }

    async fn run_handler(&self, job: &Job) -> Result<(), JobError> {
        match self.registry.handler(&job.kind) {
            Some(handler) => handler.run(job).await,
            None => Err(JobError::permanent(format!(
                "no handler for job kind `{}`",
                job.kind
            ))),
        }
    }

    /// Records the attempt's outcome: success, a retry after the backoff, or dead-lettering.
    pub async fn finish(
        &self,
        job: &Job,
        outcome: Result<(), JobError>,
    ) -> Result<Finished, AppError> {
        let now = self.clock.now();
        let worker = self.settings.worker_id.as_str();
        let mut tx = self.uow.begin().await?;
        let finished = match outcome {
            Ok(()) => {
                if tx.jobs().succeed(job.key(), worker, now).await? {
                    Finished::Succeeded
                } else {
                    Finished::LeaseLost
                }
            }
            Err(err) => {
                let retry_at = err
                    .retryable
                    .then(|| now + self.settings.backoff.delay(job.attempts));
                match tx
                    .jobs()
                    .fail(job.key(), worker, &err.message, retry_at, now)
                    .await
                {
                    Ok(JobState::Queued) => Finished::Retrying(retry_at.unwrap_or(now)),
                    Ok(_) => Finished::Dead,
                    Err(e) if e.code() == crate::ErrorCode::NotFound => Finished::LeaseLost,
                    Err(e) => return Err(e),
                }
            }
        };
        tx.commit().await?;
        super::metrics::record_finished(&job.kind, self.shard.as_ref(), &finished);
        Ok(finished)
    }

    /// Runs an already claimed `job` and records the outcome, without heartbeats (the worker
    /// loop heartbeats while it runs `execute` itself).
    pub async fn run_claimed(&self, job: &Job) -> Result<Finished, AppError> {
        let outcome = self.execute(job).await;
        self.finish(job, outcome).await
    }
}

/// The span of one attempt, a child of the enqueuing span when the job carries its context.
fn job_span(job: &Job) -> tracing::Span {
    let span = tracing::info_span!(
        "job",
        otel.name = %format!("job {}", job.kind),
        otel.kind = "consumer",
        job.kind = %job.kind,
        job.id = %job.id,
        job.attempt = job.attempts,
        tenant_id = %job.tenant,
    );
    trace_context::set_parent(&span, job.traceparent.as_deref());
    span
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::FakeWorld;
    use crate::jobs::testing::{RecordingHandler, enqueue};

    fn runner(world: &FakeWorld, registry: JobRegistry, worker: &str) -> JobRunner {
        JobRunner::new(
            world.uow.clone(),
            world.clock.clone(),
            Arc::new(registry),
            WorkerSettings {
                worker_id: worker.into(),
                lease: Duration::from_secs(30),
                backoff: Backoff {
                    base: Duration::from_secs(10),
                    max: Duration::from_secs(60),
                },
            },
        )
    }

    fn registry_with(handler: &Arc<RecordingHandler>, cap: u32) -> JobRegistry {
        let mut registry = JobRegistry::new();
        registry.register(handler.clone(), cap).unwrap();
        registry
    }

    #[tokio::test]
    async fn a_successful_job_runs_once_and_is_acknowledged() {
        let world = FakeWorld::new();
        let handler = Arc::new(RecordingHandler::new("k"));
        let r = runner(&world, registry_with(&handler, 1), "w1");
        enqueue(&world, "k", 3).await;

        let job = r.claim().await.unwrap().unwrap();
        assert_eq!(r.run_claimed(&job).await.unwrap(), Finished::Succeeded);
        assert_eq!(handler.runs(), 1);
        assert!(r.claim().await.unwrap().is_none(), "nothing left");
    }

    #[tokio::test]
    async fn failures_back_off_exponentially_then_dead_letter() {
        let world = FakeWorld::new();
        let handler = Arc::new(RecordingHandler::failing("k", JobError::retry("boom")));
        let r = runner(&world, registry_with(&handler, 1), "w1");
        enqueue(&world, "k", 3).await;
        let start = world.clock.now();

        let job = r.claim().await.unwrap().unwrap();
        let first = r.run_claimed(&job).await.unwrap();
        assert_eq!(first, Finished::Retrying(start + Duration::from_secs(10)));
        assert!(r.claim().await.unwrap().is_none(), "not due yet");

        world.clock.advance(Duration::from_secs(10));
        let job = r.claim().await.unwrap().unwrap();
        let second = r.run_claimed(&job).await.unwrap();
        assert_eq!(
            second,
            Finished::Retrying(world.clock.now() + Duration::from_secs(20)),
            "doubled"
        );

        world.clock.advance(Duration::from_secs(20));
        let job = r.claim().await.unwrap().unwrap();
        assert_eq!(r.run_claimed(&job).await.unwrap(), Finished::Dead);
        let state = world.uow.state().await;
        let dead = state.jobs.jobs.values().next().unwrap();
        assert_eq!(
            (dead.state, dead.attempts, dead.last_error.as_deref()),
            (JobState::Dead, 3, Some("boom"))
        );
    }

    #[tokio::test]
    async fn permanent_failures_and_unknown_kinds_dead_letter_at_once() {
        let world = FakeWorld::new();
        let handler = Arc::new(RecordingHandler::failing("k", JobError::permanent("bad")));
        let r = runner(&world, registry_with(&handler, 1), "w1");
        enqueue(&world, "k", 5).await;
        let job = r.claim().await.unwrap().unwrap();
        assert_eq!(r.run_claimed(&job).await.unwrap(), Finished::Dead);

        let unknown = Job {
            kind: "gone".into(),
            ..job
        };
        let err = r.execute(&unknown).await.unwrap_err();
        assert!(!err.retryable && err.message.contains("gone"), "{err:?}");
    }

    #[tokio::test]
    async fn kinds_held_back_are_not_claimed() {
        let world = FakeWorld::new();
        let handler = Arc::new(RecordingHandler::new("k"));
        let r = runner(&world, registry_with(&handler, 1), "w1");
        enqueue(&world, "k", 3).await;
        assert!(r.claim_where(|kind| kind != "k").await.unwrap().is_none());
        let job = r.claim_where(|_| true).await.unwrap().unwrap();
        assert_eq!(job.kind, "k");
    }

    #[tokio::test]
    async fn an_expired_lease_is_taken_over_and_the_old_holder_loses_it() {
        let world = FakeWorld::new();
        let handler = Arc::new(RecordingHandler::new("k"));
        let first = runner(&world, registry_with(&handler, 1), "w1");
        let second = runner(&world, registry_with(&handler, 1), "w2");
        enqueue(&world, "k", 3).await;

        let stale = first.claim().await.unwrap().unwrap();
        assert!(second.claim().await.unwrap().is_none(), "leased");
        world.clock.advance(Duration::from_secs(31));
        let taken = second.claim().await.unwrap().unwrap();
        assert_eq!((taken.id, taken.attempts), (stale.id, 2));

        assert!(!first.heartbeat(stale.key()).await.unwrap());
        assert_eq!(
            first.run_claimed(&stale).await.unwrap(),
            Finished::LeaseLost
        );
        assert!(second.heartbeat(taken.key()).await.unwrap());
        assert_eq!(
            second.run_claimed(&taken).await.unwrap(),
            Finished::Succeeded
        );
    }

    #[tokio::test]
    async fn a_failed_attempt_after_losing_the_lease_records_nothing() {
        let world = FakeWorld::new();
        let handler = Arc::new(RecordingHandler::failing("k", JobError::retry("boom")));
        let first = runner(&world, registry_with(&handler, 1), "w1");
        let second = runner(&world, registry_with(&handler, 1), "w2");
        enqueue(&world, "k", 3).await;
        let stale = first.claim().await.unwrap().unwrap();
        world.clock.advance(Duration::from_secs(31));
        let _taken = second.claim().await.unwrap().unwrap();

        assert_eq!(
            first.run_claimed(&stale).await.unwrap(),
            Finished::LeaseLost
        );
        let db = world.uow.state().await;
        let job = db.jobs.jobs.values().next().unwrap();
        assert_eq!(job.locked_by.as_deref(), Some("w2"));
    }

    #[tokio::test]
    async fn a_worker_without_handlers_claims_nothing() {
        let world = FakeWorld::new();
        enqueue(&world, "k", 3).await;
        let r = runner(&world, JobRegistry::new(), "w1");
        assert!(r.claim().await.unwrap().is_none());
    }
}
