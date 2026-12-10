//! The `worker` role: runs queued jobs and the singleton tasks (tasks 9.1, 9.2).
//!
//! - **Jobs**: up to `jobs.concurrency` jobs run at once. Each running job is heartbeated every
//!   third of its lease; when a heartbeat finds the job taken over (the lease had expired), the
//!   handler is dropped and nothing is recorded, since the new holder owns the job now. When
//!   heartbeats keep failing (database unreachable) and less than one beat of the lease is
//!   left, the handler is dropped too, before another worker can reclaim the job: a job never
//!   runs on two workers at once, and the kind's running cap holds.
//! - **Singletons**: every registered task gets a loop that steps its `SingletonRunner`, so the
//!   task runs on whichever worker node holds its lock: the holder ticks every `interval`, and
//!   standby nodes retry the lock every 10 s whatever the interval.
//! - **Holds**: a [`Hold`] keeps named job kinds and singletons from running while it is
//!   set: a `sidecar` worker that is not the only one runs no IPFS work (decision C7).
//! - **Shutdown**: on stop the worker claims nothing more, lets running jobs and ticks finish
//!   (bounded by the runtime's drain period), then releases its singleton locks so another node
//!   takes over at once. A job cut off by the drain deadline is reclaimed after its lease.
//! - **Shards** (phase 8, T11): a worker runs one [`ShardRuntime`] per shard it serves
//!   (`worker.shards`, every shard by default): the shard's job runner, its singletons on its
//!   own lock pool, its audit chain writer and its departed purge. Advisory locks live in each
//!   shard's database, so the singletons keep their names and each shard elects its own
//!   holders; their metrics carry the shard's `shard` label. The runtimes are independent: a
//!   shard that is down fails its own claims and ticks, which are retried at the poll
//!   interval, while the others keep ticking. Catalog singletons (`tenants.mover`) run once per
//!   installation on the catalog's lock ([`CatalogRuntime`]).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::AppError;
use rustdrive_application::jobs::{Finished, JobError, JobRunner, SingletonRunner, SingletonTask};
use rustdrive_application::ports::SingletonLock;
use rustdrive_application::ports::job_queue::{Job, JobKey};
use rustdrive_domain::shard::ShardId;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tracing::Instrument;

/// How the job loop paces itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoopSettings {
    /// Jobs this process runs at once.
    pub concurrency: usize,
    /// Pause between polls of an empty queue (or after a failed claim).
    pub poll_interval: Duration,
}

/// Job kinds and singletons held back while a flag is set. Running jobs are not stopped;
/// nothing more of those kinds is claimed, and held singletons give up their lock.
#[derive(Debug, Clone)]
pub struct Hold {
    names: Arc<[&'static str]>,
    held: watch::Receiver<bool>,
}

impl Hold {
    /// Holds `names` while `held` is true.
    pub fn new(names: &[&'static str], held: watch::Receiver<bool>) -> Self {
        Self {
            names: names.into(),
            held,
        }
    }

    /// Holds nothing.
    pub fn none() -> Self {
        Self::new(&[], watch::channel(false).1)
    }

    /// Whether the job kind or singleton `name` may run now.
    pub fn admits(&self, name: &str) -> bool {
        !self.names.contains(&name) || !*self.held.borrow()
    }

    /// Waits until the hold is set or lifted. A hold that can no longer change (its sender is
    /// gone, as for [`Hold::none`]) never returns.
    pub async fn changed(&mut self) {
        if self.held.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// One shard's background work.
#[derive(Debug)]
pub struct ShardRuntime {
    pub shard: ShardId,
    /// The shard's job runner, with its registered singletons.
    pub runner: Arc<JobRunner>,
    /// The shard's singleton locks.
    pub lock: Arc<dyn SingletonLock>,
    /// The shard's singletons outside the job registry, on `lock`: its audit chain writer
    /// (`audit.writer`) and its departed purge (`tenants.departed_purge`). Never held back.
    pub singletons: Vec<SingletonRunner>,
}

/// The installation-wide singletons, on the catalog's lock.
#[derive(Debug)]
pub struct CatalogRuntime {
    pub lock: Arc<dyn SingletonLock>,
    pub tasks: Vec<Arc<dyn SingletonTask>>,
}

/// Runs every shard's runtime and the catalog's singletons until `stop` turns true, then
/// drains each. `hold` applies to every shard.
///
/// # Errors
///
/// When a runtime panicked: the others are aborted, so the role ends and the process exits
/// instead of running on without that shard's jobs, singletons or audit writer.
pub async fn run_shards(
    shards: Vec<ShardRuntime>,
    catalog: Option<CatalogRuntime>,
    settings: LoopSettings,
    hold: &Hold,
    stop: &watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let mut runtimes = JoinSet::new();
    let mut names = HashMap::new();
    for shard in shards {
        let span = tracing::info_span!("shard", shard = %shard.shard);
        let (hold, stop) = (hold.clone(), stop.clone());
        let name = format!("shard {}", shard.shard);
        let work = async move {
            let mut own = JoinSet::new();
            for singleton in shard.singletons {
                own.spawn(run_singleton(singleton, Hold::none(), stop.clone()));
            }
            tokio::join!(
                run(shard.runner, shard.lock, settings, hold, stop.clone()),
                join_unwinding(own),
            );
        };
        names.insert(runtimes.spawn(work.instrument(span)).id(), name);
    }
    if let Some(catalog) = catalog {
        for task in catalog.tasks {
            let name = format!("catalog singleton {}", task.name());
            let singleton = SingletonRunner::new(catalog.lock.clone(), task);
            let work = run_singleton(singleton, hold.clone(), stop.clone());
            names.insert(runtimes.spawn(work).id(), name);
        }
    }
    while let Some(joined) = runtimes.join_next_with_id().await {
        if let Err(err) = joined {
            runtimes.abort_all();
            let name = names.remove(&err.id()).unwrap_or_default();
            anyhow::bail!("the worker runtime of {name} failed: {err}");
        }
    }
    Ok(())
}

/// Runs jobs and singletons until `stop` turns true, then drains. A loop that panics takes the
/// runtime down with it ([`run_shards`] reports it).
pub async fn run(
    runner: Arc<JobRunner>,
    lock: Arc<dyn SingletonLock>,
    settings: LoopSettings,
    hold: Hold,
    stop: watch::Receiver<bool>,
) {
    let mut loops = JoinSet::new();
    for task in runner.registry().singletons() {
        let singleton =
            SingletonRunner::new(lock.clone(), task.clone()).with_shard(runner.shard().cloned());
        loops.spawn(run_singleton(singleton, hold.clone(), stop.clone()));
    }
    loops.spawn(run_jobs(runner, settings, hold, stop));
    join_unwinding(loops).await;
}

/// Waits for every loop of `loops`; one that panicked panics here too.
async fn join_unwinding(mut loops: JoinSet<()>) {
    while let Some(joined) = loops.join_next().await {
        if let Err(err) = joined
            && err.is_panic()
        {
            std::panic::resume_unwind(err.into_panic());
        }
    }
}

/// Claims and runs jobs of the kinds `hold` admits until stopped, then waits for the running
/// ones.
pub async fn run_jobs(
    runner: Arc<JobRunner>,
    settings: LoopSettings,
    hold: Hold,
    mut stop: watch::Receiver<bool>,
) {
    let mut running = JoinSet::new();
    while !*stop.borrow() {
        let free = running.len() < settings.concurrency.max(1);
        if free && claim_into(&runner, &hold, &mut running).await {
            continue;
        }
        wait(&mut running, &mut stop, settings.poll_interval).await;
    }
    tracing::info!(running = running.len(), "worker draining");
    while running.join_next().await.is_some() {}
}

/// Claims one job and starts it; `false` when nothing was claimed.
async fn claim_into(runner: &Arc<JobRunner>, hold: &Hold, running: &mut JoinSet<()>) -> bool {
    match runner.claim_where(|kind| hold.admits(kind)).await {
        Ok(Some(job)) => {
            running.spawn(process(runner.clone(), job));
            true
        }
        Ok(None) => false,
        Err(err) => {
            tracing::warn!(error = ?err, "claiming a job failed");
            false
        }
    }
}

/// Waits for the poll interval, a finished job (a free slot, possibly under a capped kind) or
/// stop, whichever comes first.
async fn wait(running: &mut JoinSet<()>, stop: &mut watch::Receiver<bool>, poll: Duration) {
    tokio::select! {
        () = tokio::time::sleep(poll) => {}
        Some(_) = running.join_next() => {}
        _ = stop.changed() => {}
    }
}

/// Runs one claimed job while keeping its lease, then records the outcome.
#[allow(
    clippy::cognitive_complexity,
    reason = "clippy counts expanded tracing macros; SonarSource cognitive complexity is 2"
)]
pub async fn process(runner: Arc<JobRunner>, job: Job) {
    let Some(outcome) = run_leased(&runner, &job).await else {
        tracing::warn!(job = %job.id, kind = %job.kind, "lease lost; abandoning the job");
        return;
    };
    if let Err(err) = &outcome {
        tracing::warn!(job = %job.id, kind = %job.kind, error = %err, "job attempt failed");
    }
    let finished = runner.finish(&job, outcome).await;
    log_finished(&job, finished);
}

/// The handler's outcome, or `None` once the lease is lost (see [`keep_leased`]).
async fn run_leased(runner: &JobRunner, job: &Job) -> Option<Result<(), JobError>> {
    let every = runner.settings().lease / 3;
    tokio::select! {
        outcome = runner.execute(job) => Some(outcome),
        () = keep_leased(runner, job, every) => None,
    }
}

#[allow(
    clippy::cognitive_complexity,
    reason = "clippy counts expanded tracing macros; SonarSource cognitive complexity is 1"
)]
fn log_finished(job: &Job, finished: Result<Finished, AppError>) {
    match finished {
        Ok(Finished::Dead) => tracing::error!(job = %job.id, kind = %job.kind, "job dead-lettered"),
        Ok(finished) => tracing::debug!(job = %job.id, ?finished, "job finished"),
        Err(err) => tracing::warn!(job = %job.id, error = ?err, "recording the job outcome failed"),
    }
}

/// Heartbeats every `every`; returns only once the job is no longer ours. A failed heartbeat
/// (database briefly down) is retried at the next beat while the lease lasts; once less than
/// one beat of it is left without a renewal, the job counts as lost.
async fn keep_leased(runner: &JobRunner, job: &Job, every: Duration) {
    let mut lease_end = job.locked_until.unwrap_or_else(|| runner.now());
    loop {
        tokio::time::sleep(every).await;
        let sent = runner.now();
        match runner.heartbeat(job.key()).await {
            Ok(true) => lease_end = sent + runner.settings().lease,
            Ok(false) => return,
            Err(err) if runner.now() + every >= lease_end => {
                log_heartbeat_failed(job.key(), &err);
                return;
            }
            Err(err) => log_heartbeat_failed(job.key(), &err),
        }
    }
}

fn log_heartbeat_failed(job: JobKey, err: &AppError) {
    tracing::warn!(job = %job.id, error = ?err, "heartbeat failed");
}

/// Steps one singleton until stopped, then releases its lock. Between steps it waits the
/// runner's pause: the time to the next tick on the holder, at most one standby poll (10 s),
/// so a standby takes over within a poll of the holder's release (phase 7, S3a). While `hold`
/// holds it, the singleton does not step and gives up its lock; it steps again as soon as the
/// hold lifts. The runner keeps `rustdrive_singleton_held{task}` in step with the lock (0 once
/// stopped).
pub async fn run_singleton(
    mut singleton: SingletonRunner,
    mut hold: Hold,
    mut stop: watch::Receiver<bool>,
) {
    while !*stop.borrow() {
        if hold.admits(singleton.task().name()) {
            let stepped = singleton.step().await;
            log_singleton(&singleton, "singleton tick failed", stepped.err());
        } else {
            let released = singleton.release().await;
            log_singleton(
                &singleton,
                "releasing a held singleton failed",
                released.err(),
            );
        }
        tokio::select! {
            () = tokio::time::sleep(singleton.pause()) => {}
            // A lifted hold must not wait out a standby poll (up to 10 s).
            () = hold.changed() => {}
            _ = stop.changed() => {}
        }
    }
    let released = singleton.release().await;
    log_singleton(
        &singleton,
        "releasing the singleton lock failed",
        released.err(),
    );
}

fn log_singleton(singleton: &SingletonRunner, what: &str, err: Option<AppError>) {
    if let Some(err) = err {
        tracing::warn!(singleton = %singleton.task().name(), error = ?err, "{what}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_application::fakes::{FakeSingletonLock, FakeWorld};
    use rustdrive_application::jobs::testing::{CountingTask, RecordingHandler, enqueue};
    use rustdrive_application::jobs::{Backoff, JobRegistry, WorkerSettings};
    use rustdrive_application::ports::job_queue::JobState;
    use rustdrive_application::uow::{Tx, UnitOfWork};
    use std::sync::atomic::{AtomicBool, Ordering};

    fn runner(world: &FakeWorld, registry: JobRegistry, worker: &str) -> Arc<JobRunner> {
        Arc::new(JobRunner::new(
            world.uow.clone(),
            world.clock.clone(),
            Arc::new(registry),
            WorkerSettings {
                worker_id: worker.into(),
                lease: Duration::from_secs(30),
                backoff: Backoff::default(),
            },
        ))
    }

    fn registry(handler: &Arc<RecordingHandler>, cap: u32) -> JobRegistry {
        let mut registry = JobRegistry::new();
        registry.register(handler.clone(), cap).unwrap();
        registry
    }

    const FAST: LoopSettings = LoopSettings {
        concurrency: 4,
        poll_interval: Duration::from_millis(5),
    };

    async fn states(world: &FakeWorld) -> Vec<JobState> {
        world
            .uow
            .state()
            .await
            .jobs
            .jobs
            .values()
            .map(|j| j.state)
            .collect()
    }

    async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
        for _ in 0..400 {
            if done().await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("timed out waiting for {what}");
    }

    #[tokio::test]
    async fn runs_every_queued_job_once_within_the_kind_cap() {
        let world = FakeWorld::new();
        let handler = Arc::new(RecordingHandler::new("k").with_delay(Duration::from_millis(20)));
        for _ in 0..6 {
            enqueue(&world, "k", 3).await;
        }
        let (stop_tx, stop) = watch::channel(false);
        let worker = tokio::spawn(run_jobs(
            runner(&world, registry(&handler, 2), "w1"),
            FAST,
            Hold::none(),
            stop,
        ));

        until("all jobs to succeed", async || {
            states(&world)
                .await
                .iter()
                .all(|s| *s == JobState::Succeeded)
        })
        .await;
        stop_tx.send(true).unwrap();
        worker.await.unwrap();
        assert_eq!(handler.runs(), 6);
        assert_eq!(
            handler.peak(),
            2,
            "four slots, but the kind is capped at two"
        );
    }

    #[tokio::test]
    async fn stopping_lets_the_running_job_finish() {
        let world = FakeWorld::new();
        let handler = Arc::new(RecordingHandler::new("k").with_delay(Duration::from_millis(100)));
        enqueue(&world, "k", 3).await;
        let (stop_tx, stop) = watch::channel(false);
        let worker = tokio::spawn(run_jobs(
            runner(&world, registry(&handler, 1), "w1"),
            FAST,
            Hold::none(),
            stop,
        ));

        until("the job to start", async || handler.runs() == 1).await;
        stop_tx.send(true).unwrap();
        worker.await.unwrap();
        assert_eq!(
            states(&world).await,
            [JobState::Succeeded],
            "drained, not abandoned"
        );

        enqueue(&world, "k", 3).await;
        assert_eq!(handler.runs(), 1, "nothing claimed after stop");
    }

    #[tokio::test]
    async fn a_job_whose_lease_was_taken_over_is_abandoned() {
        let world = FakeWorld::new();
        let handler = Arc::new(RecordingHandler::new("k").with_delay(Duration::from_secs(30)));
        enqueue(&world, "k", 3).await;
        // A 30 ms lease, so the first heartbeat comes after 10 ms.
        let slow = Arc::new(JobRunner::new(
            world.uow.clone(),
            world.clock.clone(),
            Arc::new(registry(&handler, 1)),
            WorkerSettings {
                worker_id: "w1".into(),
                lease: Duration::from_millis(30),
                backoff: Backoff::default(),
            },
        ));
        let job = slow.claim().await.unwrap().unwrap();
        world.clock.advance(Duration::from_secs(1));
        let other = runner(&world, registry(&handler, 1), "w2");
        let taken = other.claim().await.unwrap().unwrap();
        assert_eq!(taken.id, job.id);

        tokio::time::timeout(Duration::from_secs(5), process(slow, job))
            .await
            .expect("the failed heartbeat stops the job");
        let state = world.uow.state().await;
        let held = state.jobs.jobs.values().next().unwrap();
        assert_eq!(
            (held.state, held.locked_by.as_deref()),
            (JobState::Running, Some("w2"))
        );
    }

    /// A unit of work whose database can be switched off: `begin` fails while it is down.
    #[derive(Debug)]
    struct Flaky {
        inner: Arc<dyn UnitOfWork>,
        down: AtomicBool,
    }

    #[async_trait::async_trait]
    impl UnitOfWork for Flaky {
        async fn begin(&self) -> Result<Box<dyn Tx>, AppError> {
            if self.down.load(Ordering::SeqCst) {
                return Err(AppError::unavailable("database down"));
            }
            self.inner.begin().await
        }
    }

    /// A runner with a 30 ms lease (a heartbeat every 10 ms) over a switchable database.
    fn flaky_runner(
        world: &FakeWorld,
        handler: &Arc<RecordingHandler>,
    ) -> (Arc<JobRunner>, Arc<Flaky>) {
        let db = Arc::new(Flaky {
            inner: world.uow.clone(),
            down: AtomicBool::new(false),
        });
        let runner = Arc::new(JobRunner::new(
            db.clone(),
            world.clock.clone(),
            Arc::new(registry(handler, 1)),
            WorkerSettings {
                worker_id: "w1".into(),
                lease: Duration::from_millis(30),
                backoff: Backoff::default(),
            },
        ));
        (runner, db)
    }

    #[tokio::test]
    async fn failing_heartbeats_abandon_the_job_before_its_lease_runs_out() {
        let world = FakeWorld::new();
        let handler = Arc::new(RecordingHandler::new("k").with_delay(Duration::from_secs(30)));
        enqueue(&world, "k", 3).await;
        let (runner, db) = flaky_runner(&world, &handler);
        let job = runner.claim().await.unwrap().unwrap();
        db.down.store(true, Ordering::SeqCst);
        // 25 of the 30 ms are gone: the next beat would come after the lease ended.
        world.clock.advance(Duration::from_millis(25));

        tokio::time::timeout(Duration::from_secs(5), process(runner, job))
            .await
            .expect("an unrenewable lease stops the job");
        let state = world.uow.state().await;
        let held = state.jobs.jobs.values().next().unwrap();
        assert_eq!(
            (held.state, held.locked_by.as_deref()),
            (JobState::Running, Some("w1")),
            "nothing recorded; the job is reclaimed after its lease"
        );
    }

    #[tokio::test]
    async fn a_brief_heartbeat_outage_within_the_lease_keeps_the_job() {
        let world = FakeWorld::new();
        let handler = Arc::new(RecordingHandler::new("k").with_delay(Duration::from_millis(100)));
        enqueue(&world, "k", 3).await;
        let (runner, db) = flaky_runner(&world, &handler);
        let job = runner.claim().await.unwrap().unwrap();
        db.down.store(true, Ordering::SeqCst);

        let running = tokio::spawn(process(runner, job));
        tokio::time::sleep(Duration::from_millis(40)).await;
        db.down.store(false, Ordering::SeqCst);
        running.await.unwrap();
        assert_eq!(states(&world).await, [JobState::Succeeded]);
    }

    #[tokio::test]
    async fn heartbeats_keep_a_long_job_leased() {
        let world = FakeWorld::new();
        let handler = Arc::new(RecordingHandler::new("k").with_delay(Duration::from_millis(100)));
        enqueue(&world, "k", 3).await;
        let r = runner(&world, registry(&handler, 1), "w1");
        let job = r.claim().await.unwrap().unwrap();
        let first_lease = job.locked_until.unwrap();
        world.clock.advance(Duration::from_secs(20));
        let beat = r.heartbeat(job.key()).await.unwrap();
        assert!(beat);
        let state = world.uow.state().await;
        assert!(
            state
                .jobs
                .jobs
                .values()
                .next()
                .unwrap()
                .locked_until
                .unwrap()
                > first_lease
        );
        process(r, job).await;
        assert_eq!(states(&world).await, [JobState::Succeeded]);
    }

    #[tokio::test]
    async fn two_worker_nodes_run_each_singleton_on_one_only() {
        let world = FakeWorld::new();
        let lock: Arc<dyn SingletonLock> = Arc::new(FakeSingletonLock::default());
        // Each node has its own instance of the same-named task, so ticks show which node ran.
        let tasks = [
            Arc::new(CountingTask::new("trash.purge")),
            Arc::new(CountingTask::new("trash.purge")),
        ];
        let (stop_tx, stop) = watch::channel(false);
        let nodes: Vec<_> = tasks
            .iter()
            .enumerate()
            .map(|(n, task)| {
                let mut registry = JobRegistry::new();
                registry.register_singleton(task.clone()).unwrap();
                let node = runner(&world, registry, &format!("n{n}"));
                tokio::spawn(run(node, lock.clone(), FAST, Hold::none(), stop.clone()))
            })
            .collect();

        until("ticks", async || {
            tasks.iter().map(|t| t.ticks()).sum::<usize>() >= 5
        })
        .await;
        let ticks: Vec<usize> = tasks.iter().map(|t| t.ticks()).collect();
        assert!(ticks.contains(&0), "one node only: {ticks:?}");
        stop_tx.send(true).unwrap();
        for node in nodes {
            node.await.unwrap();
        }
        assert!(
            lock.try_acquire("trash.purge").await.unwrap().is_some(),
            "released on stop"
        );
    }

    /// A task with a long interval, as `trash.purge` (15 min), counting its ticks.
    #[derive(Debug, Default)]
    struct Hourly(std::sync::atomic::AtomicUsize);

    #[async_trait::async_trait]
    impl rustdrive_application::jobs::SingletonTask for Hourly {
        fn name(&self) -> &'static str {
            "hourly"
        }

        fn interval(&self) -> Duration {
            Duration::from_hours(1)
        }

        async fn tick(
            &self,
            _guard: &mut dyn rustdrive_application::ports::singleton_lock::SingletonGuard,
        ) -> Result<(), AppError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_standby_takes_over_a_long_interval_task_one_poll_after_the_holder_stops() {
        let lock: Arc<dyn SingletonLock> = Arc::new(FakeSingletonLock::default());
        let tasks = [Arc::new(Hourly::default()), Arc::new(Hourly::default())];
        let poll = Duration::from_millis(20);
        let node = |task: &Arc<Hourly>| {
            let (stop_tx, stop) = watch::channel(false);
            let runner = SingletonRunner::new(lock.clone(), task.clone()).with_standby_poll(poll);
            (
                stop_tx,
                tokio::spawn(run_singleton(runner, Hold::none(), stop)),
            )
        };
        let (stop_a, a) = node(&tasks[0]);
        until("the first node to tick", async || {
            tasks[0].0.load(Ordering::SeqCst) == 1
        })
        .await;
        let (stop_b, b) = node(&tasks[1]);
        tokio::time::sleep(poll * 5).await;
        assert_eq!(tasks[1].0.load(Ordering::SeqCst), 0, "standby while held");

        stop_a.send(true).unwrap();
        a.await.unwrap();
        // `until` gives up after 2 s: taken over within polls, not the hour-long interval.
        until("the standby to take over", async || {
            tasks[1].0.load(Ordering::SeqCst) == 1
        })
        .await;
        assert_eq!(
            tasks[0].0.load(Ordering::SeqCst),
            1,
            "one tick per interval"
        );
        stop_b.send(true).unwrap();
        b.await.unwrap();
    }

    #[tokio::test]
    async fn held_kinds_and_singletons_wait_until_the_hold_lifts() {
        let world = FakeWorld::new();
        let lock: Arc<dyn SingletonLock> = Arc::new(FakeSingletonLock::default());
        let pins = Arc::new(RecordingHandler::new("ipfs.pin"));
        let other = Arc::new(RecordingHandler::new("k"));
        let sweep = Arc::new(CountingTask::new("ipfs.orphan_sweep"));
        let mut registry = registry(&pins, 1);
        registry.register(other.clone(), 1).unwrap();
        registry.register_singleton(sweep.clone()).unwrap();
        enqueue(&world, "ipfs.pin", 3).await;
        enqueue(&world, "k", 3).await;
        let (lift, flag) = watch::channel(true);
        let hold = Hold::new(&["ipfs.pin", "ipfs.orphan_sweep"], flag);
        let (stop_tx, stop) = watch::channel(false);
        let node = runner(&world, registry, "w2");
        let worker = tokio::spawn(run(node, lock, FAST, hold, stop));

        until("the other kind to run", async || other.runs() == 1).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!((pins.runs(), sweep.ticks()), (0, 0), "held back");

        lift.send(false).unwrap();
        until("the held kind to run", async || pins.runs() == 1).await;
        until("the held singleton to tick", async || sweep.ticks() > 0).await;
        stop_tx.send(true).unwrap();
        worker.await.unwrap();
    }

    /// `rustdrive_singleton_held{task}`: 0 while another node holds the lock, 1 once this node
    /// takes it, 0 again after it stops (phase 7, S2).
    #[tokio::test]
    async fn the_held_gauge_follows_the_lock() {
        let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        let _local = metrics::set_default_local_recorder(&recorder);
        let held = || {
            let text = handle.render();
            let series = r#"rustdrive_singleton_held{task="trash.purge"} "#;
            let line = text.lines().find_map(|l| l.strip_prefix(series));
            line.map(str::to_owned)
        };
        let lock: Arc<dyn SingletonLock> = Arc::new(FakeSingletonLock::default());
        let other = lock.try_acquire("trash.purge").await.unwrap().unwrap();
        let task = Arc::new(CountingTask::new("trash.purge"));
        let runner = SingletonRunner::new(lock.clone(), task.clone())
            .with_standby_poll(Duration::from_millis(5));
        let (stop_tx, stop) = watch::channel(false);
        let node = tokio::spawn(run_singleton(runner, Hold::none(), stop));

        until("a standby step", async || held().is_some()).await;
        assert_eq!(held().as_deref(), Some("0"));
        other.release().await.unwrap();
        until("the takeover", async || held().as_deref() == Some("1")).await;
        stop_tx.send(true).unwrap();
        node.await.unwrap();
        assert_eq!(held().as_deref(), Some("0"), "released on stop");
    }

    /// A shard's registered singletons report `rustdrive_singleton_held{task,shard}` with the
    /// shard of its runner (phase 8, T22).
    #[tokio::test]
    async fn a_shards_singletons_report_their_shard() {
        let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        let _local = metrics::set_default_local_recorder(&recorder);
        let series = r#"rustdrive_singleton_held{task="trash.purge",shard="s1"} 1"#;
        let world = FakeWorld::new();
        let mut registry = JobRegistry::new();
        registry
            .register_singleton(Arc::new(CountingTask::new("trash.purge")))
            .unwrap();
        let s1 = ShardId::parse("s1").unwrap();
        let node = Arc::new(Arc::unwrap_or_clone(runner(&world, registry, "n0")).with_shard(s1));
        let lock: Arc<dyn SingletonLock> = Arc::new(FakeSingletonLock::default());
        let (stop_tx, stop) = watch::channel(false);
        let worker = run(node, lock, FAST, Hold::none(), stop);
        let held = async {
            until("the labelled held gauge", async || {
                handle.render().contains(series)
            })
            .await;
            stop_tx.send(true).unwrap();
        };
        tokio::join!(worker, held);
    }

    #[test]
    fn a_hold_admits_what_it_does_not_name_or_while_lifted() {
        let (lift, flag) = watch::channel(true);
        let hold = Hold::new(&["ipfs.pin"], flag);
        assert!(!hold.admits("ipfs.pin"));
        assert!(hold.admits("trash.purge"));
        lift.send(false).unwrap();
        assert!(hold.admits("ipfs.pin"));
        assert!(Hold::none().admits("ipfs.pin"));
    }

    /// A shard's runtime over `uow` (its database) and `lock` (its advisory locks), with a
    /// `trash.purge` instance of its own and job kind `k`.
    fn shard_runtime(
        id: &str,
        (world, uow): (&FakeWorld, Arc<dyn UnitOfWork>),
        lock: &Arc<dyn SingletonLock>,
        node: &str,
    ) -> (ShardRuntime, Arc<CountingTask>, Arc<RecordingHandler>) {
        let purge = Arc::new(CountingTask::new("trash.purge"));
        let jobs = Arc::new(RecordingHandler::new("k"));
        let mut registry = registry(&jobs, 1);
        registry.register_singleton(purge.clone()).unwrap();
        let audit = Arc::new(CountingTask::new("audit.writer"));
        let settings = WorkerSettings {
            worker_id: node.into(),
            lease: Duration::from_secs(30),
            backoff: Backoff::default(),
        };
        let runner = JobRunner::new(uow, world.clock.clone(), Arc::new(registry), settings);
        let runtime = ShardRuntime {
            shard: ShardId::parse(id).unwrap(),
            runner: Arc::new(runner),
            lock: lock.clone(),
            singletons: vec![SingletonRunner::new(lock.clone(), audit)],
        };
        (runtime, purge, jobs)
    }

    /// Two worker nodes serving `s0` and `s1`: each shard's singleton runs on one node only,
    /// elected on that shard's own locks (phase 8, T11).
    #[tokio::test]
    async fn each_shard_elects_one_holder_per_singleton() {
        let worlds = [FakeWorld::new(), FakeWorld::new()];
        let locks: [Arc<dyn SingletonLock>; 2] = [
            Arc::new(FakeSingletonLock::default()),
            Arc::new(FakeSingletonLock::default()),
        ];
        let (stop_tx, stop) = watch::channel(false);
        let mut purges = Vec::new();
        let mut nodes = Vec::new();
        for node in ["n0", "n1"] {
            let mut runtimes = Vec::new();
            for (n, id) in ["s0", "s1"].into_iter().enumerate() {
                let world = (&worlds[n], worlds[n].uow.clone() as Arc<dyn UnitOfWork>);
                let (runtime, purge, _) = shard_runtime(id, world, &locks[n], node);
                purges.push((id, purge));
                runtimes.push(runtime);
            }
            let stop = stop.clone();
            nodes.push(tokio::spawn(async move {
                run_shards(runtimes, None, FAST, &Hold::none(), &stop)
                    .await
                    .unwrap();
            }));
        }
        let ticking = |id: &str| {
            purges
                .iter()
                .filter(|(s, p)| *s == id && p.ticks() > 0)
                .count()
        };
        until("both shards to tick", async || {
            ticking("s0") > 0 && ticking("s1") > 0
        })
        .await;
        assert_eq!(
            (ticking("s0"), ticking("s1")),
            (1, 1),
            "one holder per shard"
        );
        stop_tx.send(true).unwrap();
        for node in nodes {
            node.await.unwrap();
        }
    }

    /// A lock that cannot reach its database.
    #[derive(Debug)]
    struct DownLock;

    #[async_trait::async_trait]
    impl SingletonLock for DownLock {
        async fn try_acquire(
            &self,
            _name: &str,
        ) -> Result<
            Option<Box<dyn rustdrive_application::ports::singleton_lock::SingletonGuard>>,
            AppError,
        > {
            Err(AppError::unavailable("the database is unavailable"))
        }
    }

    /// `s1` down: `s0`'s jobs and singletons keep running (T23).
    #[tokio::test]
    async fn a_shard_that_is_down_does_not_stop_the_others() {
        let (up, down) = (FakeWorld::new(), FakeWorld::new());
        enqueue(&up, "k", 3).await;
        enqueue(&down, "k", 3).await;
        let up_lock: Arc<dyn SingletonLock> = Arc::new(FakeSingletonLock::default());
        let (s0, purge0, jobs0) = shard_runtime("s0", (&up, up.uow.clone()), &up_lock, "n0");
        let down_lock: Arc<dyn SingletonLock> = Arc::new(DownLock);
        let unreachable = Arc::new(Flaky {
            inner: down.uow.clone(),
            down: AtomicBool::new(true),
        });
        let (s1, purge1, jobs1) = shard_runtime("s1", (&down, unreachable), &down_lock, "n0");
        let (stop_tx, stop) = watch::channel(false);
        let node = tokio::spawn(async move {
            run_shards(vec![s0, s1], None, FAST, &Hold::none(), &stop)
                .await
                .unwrap();
        });
        until("s0 to work", async || {
            jobs0.runs() == 1 && purge0.ticks() > 0
        })
        .await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!((jobs1.runs(), purge1.ticks()), (0, 0), "s1 is down");
        stop_tx.send(true).unwrap();
        node.await.unwrap();
    }

    /// A singleton whose tick panics.
    #[derive(Debug)]
    struct Panicking(&'static str);

    #[async_trait::async_trait]
    impl SingletonTask for Panicking {
        fn name(&self) -> &str {
            self.0
        }

        fn interval(&self) -> Duration {
            Duration::from_millis(10)
        }

        async fn tick(
            &self,
            _guard: &mut dyn rustdrive_application::ports::singleton_lock::SingletonGuard,
        ) -> Result<(), AppError> {
            panic!("{} panicked", self.0)
        }
    }

    /// Runs `runtimes` until they fail; a run that is still going after 5 s fails the test.
    async fn failure_of(runtimes: Vec<ShardRuntime>) -> String {
        let (_stop_tx, stop) = watch::channel(false);
        let hold = Hold::none();
        let ran = run_shards(runtimes, None, FAST, &hold, &stop);
        let ran = tokio::time::timeout(Duration::from_secs(5), ran).await;
        ran.expect("the role kept running").unwrap_err().to_string()
    }

    /// A shard's runtime that panics (its audit writer here) ends the role with an error naming
    /// the shard, instead of the shard's work stopping silently.
    #[tokio::test]
    async fn a_panicking_shard_runtime_fails_the_role() {
        let (w0, w1) = (FakeWorld::new(), FakeWorld::new());
        let lock: Arc<dyn SingletonLock> = Arc::new(FakeSingletonLock::default());
        let (s0, _, _) = shard_runtime("s0", (&w0, w0.uow.clone()), &lock, "n0");
        let other: Arc<dyn SingletonLock> = Arc::new(FakeSingletonLock::default());
        let (mut s1, _, _) = shard_runtime("s1", (&w1, w1.uow.clone()), &other, "n0");
        s1.singletons = vec![SingletonRunner::new(
            other,
            Arc::new(Panicking("audit.writer")),
        )];
        let err = failure_of(vec![s0, s1]).await;
        assert!(err.contains("shard s1"), "{err}");
    }

    /// A registered singleton that panics takes its shard's runtime down too.
    #[tokio::test]
    async fn a_panicking_singleton_fails_its_shard_runtime() {
        let world = FakeWorld::new();
        let lock: Arc<dyn SingletonLock> = Arc::new(FakeSingletonLock::default());
        let jobs = Arc::new(RecordingHandler::new("k"));
        let mut registry = registry(&jobs, 1);
        registry
            .register_singleton(Arc::new(Panicking("trash.purge")))
            .unwrap();
        let settings = WorkerSettings {
            worker_id: "n0".into(),
            lease: Duration::from_secs(30),
            backoff: Backoff::default(),
        };
        let runner = JobRunner::new(
            world.uow.clone(),
            world.clock.clone(),
            Arc::new(registry),
            settings,
        );
        let runtime = ShardRuntime {
            shard: ShardId::parse("s0").unwrap(),
            runner: Arc::new(runner),
            lock: lock.clone(),
            singletons: vec![SingletonRunner::new(
                lock,
                Arc::new(CountingTask::new("audit.writer")),
            )],
        };
        let err = failure_of(vec![runtime]).await;
        assert!(err.contains("shard s0"), "{err}");
    }

    /// Catalog singletons run on the catalog's lock, once per installation.
    #[tokio::test]
    async fn catalog_singletons_tick_on_the_catalog_lock() {
        let lock: Arc<dyn SingletonLock> = Arc::new(FakeSingletonLock::default());
        let task = Arc::new(CountingTask::new("catalog.routes_reconcile"));
        let catalog = CatalogRuntime {
            lock: lock.clone(),
            tasks: vec![task.clone()],
        };
        let (stop_tx, stop) = watch::channel(false);
        let node = tokio::spawn(async move {
            run_shards(Vec::new(), Some(catalog), FAST, &Hold::none(), &stop)
                .await
                .unwrap();
        });
        until("the catalog task to tick", async || task.ticks() > 0).await;
        let taken = lock.try_acquire("catalog.routes_reconcile").await.unwrap();
        assert!(taken.is_none(), "held by the catalog runtime");
        stop_tx.send(true).unwrap();
        node.await.unwrap();
    }
}
