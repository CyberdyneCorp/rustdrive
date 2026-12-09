//! The job queue's metrics (phase 7, decision S12).
//!
//! - **Queue gauges** (`rustdrive_jobs_{ready,oldest_ready_seconds,running,dead}{kind}`): the
//!   cluster-wide queue, refreshed by [`QueueGauges::refresh`] when a worker node is scraped,
//!   with one grouped query at most every [`QUEUE_REFRESH`]. Every worker reports the same
//!   values, so dashboards take the maximum.
//! - **Outcomes** (`rustdrive_jobs_finished_total{kind,outcome}`): the attempts this node
//!   finished, recorded by [`JobRunner::finish`](crate::jobs::JobRunner::finish).
//! - **Leadership** (`rustdrive_singleton_held{task}`): 1 while this node holds the task's
//!   singleton lock, 0 otherwise; the sum over the nodes is 1.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

use crate::error::AppError;
use crate::jobs::Finished;
use crate::ports::Clock;
use crate::ports::job_queue::KindStats;
use crate::uow::UnitOfWork;

pub const JOBS_READY: &str = "rustdrive_jobs_ready";
pub const JOBS_OLDEST_READY: &str = "rustdrive_jobs_oldest_ready_seconds";
pub const JOBS_RUNNING: &str = "rustdrive_jobs_running";
pub const JOBS_DEAD: &str = "rustdrive_jobs_dead";
pub const JOBS_FINISHED: &str = "rustdrive_jobs_finished_total";
pub const SINGLETON_HELD: &str = "rustdrive_singleton_held";

/// The shortest time between two queue queries of one node.
pub const QUEUE_REFRESH: Duration = Duration::from_secs(15);

/// Every outcome label of [`JOBS_FINISHED`].
pub const OUTCOMES: [&str; 4] = ["succeeded", "retrying", "dead", "lease_lost"];

fn outcome(finished: &Finished) -> &'static str {
    match finished {
        Finished::Succeeded => "succeeded",
        Finished::Retrying(_) => "retrying",
        Finished::Dead => "dead",
        Finished::LeaseLost => "lease_lost",
    }
}

/// Counts one finished attempt of `kind`.
pub fn record_finished(kind: &str, finished: &Finished) {
    let outcome = outcome(finished);
    metrics::counter!(JOBS_FINISHED, "kind" => kind.to_owned(), "outcome" => outcome).increment(1);
}

/// Sets whether this node holds the singleton lock of `task`.
pub fn record_singleton_held(task: &str, held: bool) {
    metrics::gauge!(SINGLETON_HELD, "task" => task.to_owned()).set(if held { 1.0 } else { 0.0 });
}

/// Exposes the outcome counters of `kinds` at zero, so a worker's first scrape lists them.
pub fn register_kinds<'a>(kinds: impl IntoIterator<Item = &'a str>) {
    for kind in kinds {
        for outcome in OUTCOMES {
            metrics::counter!(JOBS_FINISHED, "kind" => kind.to_owned(), "outcome" => outcome)
                .increment(0);
        }
    }
}

/// The queue gauges of one worker node.
#[derive(Debug, Clone)]
pub struct QueueGauges {
    uow: Arc<dyn UnitOfWork>,
    clock: Arc<dyn Clock>,
    /// The kinds this node handles: always reported, at 0 when nothing is queued.
    kinds: Arc<[String]>,
    /// When the last query ran, and the kinds it reported (set back to 0 once they are gone).
    last: Arc<Mutex<Last>>,
}

#[derive(Debug, Default)]
struct Last {
    at: Option<Instant>,
    seen: Vec<String>,
}

impl QueueGauges {
    pub fn new(uow: Arc<dyn UnitOfWork>, clock: Arc<dyn Clock>, kinds: Vec<String>) -> Self {
        Self {
            uow,
            clock,
            kinds: kinds.into(),
            last: Arc::new(Mutex::new(Last::default())),
        }
    }

    /// Queries the queue and sets the gauges, unless the last query is less than
    /// [`QUEUE_REFRESH`] old. A failed query leaves the previous values.
    pub async fn refresh(&self) -> Result<(), AppError> {
        if !self.due() {
            return Ok(());
        }
        let now = self.clock.now();
        let mut tx = self.uow.begin().await?;
        let stats = tx.jobs().stats(now).await;
        tx.rollback().await?;
        self.publish(&stats?, now);
        Ok(())
    }

    /// Claims the next refresh slot: concurrent scrapes query once.
    fn due(&self) -> bool {
        let mut last = self.lock();
        let now = Instant::now();
        if last.at.is_some_and(|at| now < at + QUEUE_REFRESH) {
            return false;
        }
        last.at = Some(now);
        true
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Last> {
        self.last.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets every kind of `stats`, and 0 for the node's kinds and those reported last time
    /// that have nothing left.
    fn publish(&self, stats: &[KindStats], now: rustdrive_domain::Timestamp) {
        let mut last = self.lock();
        let reported: Vec<String> = stats.iter().map(|s| s.kind.clone()).collect();
        let idle = self.kinds.iter().chain(&last.seen);
        for kind in idle.filter(|k| !reported.contains(k)) {
            set_kind(kind, 0, 0.0, 0, 0);
        }
        for s in stats {
            let age = s
                .oldest_ready
                .map_or(0.0, |at| (now - at).as_seconds_f64().max(0.0));
            set_kind(&s.kind, s.ready, age, s.running, s.dead);
        }
        last.seen = reported;
    }
}

#[allow(
    clippy::cast_precision_loss,
    reason = "queue counts stay far below 2^52"
)]
fn set_kind(kind: &str, ready: u64, oldest_ready: f64, running: u64, dead: u64) {
    let gauge = |name: &'static str, value: f64| {
        metrics::gauge!(name, "kind" => kind.to_owned()).set(value);
    };
    gauge(JOBS_READY, ready as f64);
    gauge(JOBS_OLDEST_READY, oldest_ready);
    gauge(JOBS_RUNNING, running as f64);
    gauge(JOBS_DEAD, dead as f64);
}

/// HELP texts (called by [`crate::metrics::describe`]).
pub(crate) fn describe() {
    use metrics::{Unit, describe_counter, describe_gauge};
    describe_gauge!(JOBS_READY, "Jobs ready to run, by kind");
    describe_gauge!(
        JOBS_OLDEST_READY,
        Unit::Seconds,
        "Age of the oldest ready job, by kind"
    );
    describe_gauge!(
        JOBS_RUNNING,
        "Jobs claimed and running in the cluster, by kind"
    );
    describe_gauge!(JOBS_DEAD, "Dead-lettered jobs, by kind");
    describe_counter!(
        JOBS_FINISHED,
        "Jobs this node finished, by kind and outcome"
    );
    describe_gauge!(
        SINGLETON_HELD,
        "1 while this node holds the singleton lock of the task, 0 otherwise"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::FakeWorld;
    use crate::jobs::testing::{RecordingHandler, enqueue};
    use crate::jobs::{Backoff, JobError, JobRegistry, JobRunner, WorkerSettings};
    use crate::metrics::testing::recorded;

    fn gauges(world: &FakeWorld) -> QueueGauges {
        QueueGauges::new(
            world.uow.clone(),
            world.clock.clone(),
            vec!["k".into(), "idle".into()],
        )
    }

    fn runner(world: &FakeWorld, handler: Arc<RecordingHandler>) -> JobRunner {
        let mut registry = JobRegistry::new();
        registry.register(handler, 1).unwrap();
        JobRunner::new(
            world.uow.clone(),
            world.clock.clone(),
            Arc::new(registry),
            WorkerSettings {
                worker_id: "w1".into(),
                lease: Duration::from_secs(30),
                backoff: Backoff::default(),
            },
        )
    }

    #[tokio::test(start_paused = true)]
    async fn a_dead_lettered_job_shows_in_the_dead_gauge_and_the_outcome_counter() {
        let world = FakeWorld::new();
        let gauges = gauges(&world);
        let handler = Arc::new(RecordingHandler::failing("k", JobError::permanent("bad")));
        let r = runner(&world, handler);
        let ((), got) = recorded(async {
            enqueue(&world, "k", 3).await;
            gauges.refresh().await.unwrap();
            let job = r.claim().await.unwrap().unwrap();
            assert_eq!(r.run_claimed(&job).await.unwrap(), Finished::Dead);
            // Within the refresh period nothing is queried; after it, the dead job shows.
            gauges.refresh().await.unwrap();
            tokio::time::advance(QUEUE_REFRESH).await;
            gauges.refresh().await.unwrap();
        })
        .await;
        let kind = [("kind", "k")];
        assert_eq!(got.value(JOBS_DEAD, &kind), Some(1.0));
        assert_eq!(got.value(JOBS_READY, &kind), Some(0.0), "gone from ready");
        assert_eq!(got.value(JOBS_DEAD, &[("kind", "idle")]), Some(0.0));
        let dead = [("kind", "k"), ("outcome", "dead")];
        assert_eq!(got.value(JOBS_FINISHED, &dead), Some(1.0));
    }

    #[tokio::test(start_paused = true)]
    async fn ready_jobs_report_their_count_and_age() {
        let world = FakeWorld::new();
        let gauges = gauges(&world);
        let ((), got) = recorded(async {
            enqueue(&world, "k", 3).await;
            enqueue(&world, "other", 3).await;
            world.clock.advance(Duration::from_secs(40));
            gauges.refresh().await.unwrap();
        })
        .await;
        assert_eq!(got.value(JOBS_READY, &[("kind", "k")]), Some(1.0));
        assert_eq!(got.value(JOBS_OLDEST_READY, &[("kind", "k")]), Some(40.0));
        assert_eq!(
            got.value(JOBS_READY, &[("kind", "other")]),
            Some(1.0),
            "every kind"
        );
        assert_eq!(got.value(JOBS_RUNNING, &[("kind", "idle")]), Some(0.0));
    }

    /// A job left running by a crashed worker is claimable once its lease ends: the gauges
    /// count it as ready, waiting since the lease ended, not as an empty queue.
    #[tokio::test(start_paused = true)]
    async fn an_expired_lease_counts_as_ready_since_it_ended() {
        let world = FakeWorld::new();
        let gauges = gauges(&world);
        let r = runner(&world, Arc::new(RecordingHandler::new("k")));
        let ((), got) = recorded(async {
            enqueue(&world, "k", 3).await;
            r.claim().await.unwrap().unwrap();
            world.clock.advance(Duration::from_secs(30 + 20));
            gauges.refresh().await.unwrap();
        })
        .await;
        let kind = [("kind", "k")];
        assert_eq!(got.value(JOBS_READY, &kind), Some(1.0));
        assert_eq!(got.value(JOBS_RUNNING, &kind), Some(0.0));
        assert_eq!(got.value(JOBS_OLDEST_READY, &kind), Some(20.0));
    }

    #[tokio::test]
    async fn the_held_gauge_and_registered_outcomes() {
        let ((), got) = recorded(async {
            register_kinds(["k"]);
            record_singleton_held("trash.purge", true);
            record_singleton_held("audit.writer", false);
        })
        .await;
        for outcome in OUTCOMES {
            let labels = [("kind", "k"), ("outcome", outcome)];
            assert_eq!(got.value(JOBS_FINISHED, &labels), Some(0.0), "{outcome}");
        }
        assert_eq!(
            got.value(SINGLETON_HELD, &[("task", "trash.purge")]),
            Some(1.0)
        );
        assert_eq!(
            got.value(SINGLETON_HELD, &[("task", "audit.writer")]),
            Some(0.0)
        );
    }
}
