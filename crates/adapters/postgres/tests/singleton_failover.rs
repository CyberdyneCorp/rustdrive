//! Singleton takeover within 30 s for a 15-minute task (phase 7, task 1.1; streams.md S3).
//!
//! A standby polls the lock every 10 s whatever the task's interval, so it takes over within one
//! poll of the holder's release or of the holder's session ending. A holder that vanishes
//! without closing its connection is cut off by the lock session's TCP keepalives, or by its
//! `tcp_user_timeout` while the server has unacknowledged data in flight (about 20 s either way).
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL`; skipped otherwise (with a `skipping` line), or failed when
//! `RUSTDRIVE_REQUIRE_DATABASE` is set. The tests take real time (one standby poll each, and
//! about 30 s for the blackholes), so they run concurrently and use their own lock names.
//!
//! The blackhole tests also need Docker: a userspace relay cannot stop its kernel from answering
//! keepalive probes, so the holder reaches a throwaway Postgres container (the image pinned in
//! `deploy/compose.yaml`) through a relay container that is then disconnected from their
//! network. Without Docker they skip, unless `RUSTDRIVE_TEST_REQUIRE_DOCKER` is set, or
//! `RUSTDRIVE_REQUIRE_DATABASE` is set on GitHub Actions (`GITHUB_ACTIONS`), whose runners have
//! Docker: then they fail, so CI cannot pass the takeover proof by skipping it.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::jobs::singleton::SINGLETON_STANDBY_POLL;
use rustdrive_application::jobs::{SingletonRunner, SingletonTask, Step};
use rustdrive_application::ports::SingletonLock;
use rustdrive_application::ports::singleton_lock::SingletonGuard;
use rustdrive_postgres::PgSingletonLock;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use tokio::time::Instant;
use uuid::Uuid;

/// Slack for scheduling and round trips on top of the budgets under test.
const SLACK: Duration = Duration::from_secs(1);

/// The channel a blackholed holder listens on, so a `NOTIFY` leaves data in flight to it.
const IN_FLIGHT_CHANNEL: &str = "rustdrive_p7_blackhole";

/// A task with `trash.purge`'s 15-minute interval, counting its ticks.
#[derive(Debug)]
struct Slow {
    name: String,
    ticks: AtomicUsize,
}

impl Slow {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            name: format!("p7.failover.{}", Uuid::new_v4()),
            ticks: AtomicUsize::new(0),
        })
    }
}

#[async_trait]
impl SingletonTask for Slow {
    fn name(&self) -> &str {
        &self.name
    }

    fn interval(&self) -> Duration {
        Duration::from_mins(15)
    }

    async fn tick(&self, _guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        self.ticks.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

/// The admin URL of the test server; `None` (with a `skipping` line) when it is unset. Panics
/// instead when `RUSTDRIVE_REQUIRE_DATABASE` is set, so CI cannot pass these tests by skipping.
fn database_url() -> Option<String> {
    let url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok();
    if url.is_none() {
        assert!(
            std::env::var_os("RUSTDRIVE_REQUIRE_DATABASE").is_none(),
            "RUSTDRIVE_REQUIRE_DATABASE is set but RUSTDRIVE_TEST_DATABASE_URL is not"
        );
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL is not set");
    }
    url
}

/// A one-connection pool: a node's lock pool, whose only session is the one holding the lock.
async fn node_pool(url: &str) -> PgPool {
    PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(5))
        .connect(url)
        .await
        .unwrap()
}

fn node(pool: &PgPool, task: &Arc<Slow>) -> SingletonRunner {
    SingletonRunner::new(
        Arc::new(PgSingletonLock::with_pool(pool.clone())),
        task.clone(),
    )
}

/// The backend pid of a one-connection pool's session.
async fn backend_pid(pool: &PgPool) -> i32 {
    sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Steps `runner` at its own pace (as the worker loop does) until it runs a tick, and returns
/// how long that took from `since`. Panics after `limit`.
async fn until_ran(runner: &mut SingletonRunner, since: Instant, limit: Duration) -> Duration {
    loop {
        tokio::time::sleep(runner.pause()).await;
        if matches!(runner.step().await, Ok(Step::Ran)) {
            return since.elapsed();
        }
        assert!(since.elapsed() < limit, "no takeover within {limit:?}");
    }
}

/// Takes and releases a lock on `url`'s server and checks the lock session's TCP settings.
/// `tcp_user_timeout` exists only where the server's OS has `TCP_USER_TIMEOUT` (Linux, as in CI,
/// the dev stack and the blackhole container); elsewhere Postgres accepts the `SET` and reports 0.
async fn assert_lock_session_settings(url: &str) {
    let pool = node_pool(url).await;
    let pid = backend_pid(&pool).await;
    let lock = PgSingletonLock::with_pool(pool.clone());
    let guard = lock.try_acquire(&Slow::new().name).await.unwrap().unwrap();
    guard.release().await.unwrap();

    // Session settings outlive the lock: read them on the same (only) connection.
    assert_eq!(backend_pid(&pool).await, pid, "the lock's session");
    let linux: bool = sqlx::query_scalar("SELECT version() ILIKE '%linux%'")
        .fetch_one(&pool)
        .await
        .unwrap();
    let settings: Vec<(String, String)> = sqlx::query_as(
        "SELECT name, setting FROM pg_settings
         WHERE name LIKE 'tcp\\_keepalives\\_%' OR name = 'tcp_user_timeout' ORDER BY name",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let want = [
        ("tcp_keepalives_count", "3"),
        ("tcp_keepalives_idle", "5"),
        ("tcp_keepalives_interval", "5"),
        ("tcp_user_timeout", if linux { "20000" } else { "0" }),
    ];
    let got: Vec<(&str, &str)> = settings
        .iter()
        .map(|(n, s)| (n.as_str(), s.as_str()))
        .collect();
    assert_eq!(got, want, "server on Linux: {linux}");
}

#[tokio::test]
async fn the_lock_session_sets_short_tcp_keepalives_and_user_timeout() {
    let Some(url) = database_url() else {
        return;
    };
    assert_lock_session_settings(&url).await;
}

#[tokio::test]
async fn a_standby_takes_a_15_minute_task_within_10_s_of_the_holders_release() {
    let Some(url) = database_url() else {
        return;
    };
    let task = Slow::new();
    let mut a = node(&node_pool(&url).await, &task);
    let mut b = node(&node_pool(&url).await, &task);
    assert_eq!(a.step().await.unwrap(), Step::Ran);
    assert_eq!(b.step().await.unwrap(), Step::Standby);

    // Released right after the standby's step: the worst case, a full poll away.
    a.release().await.unwrap();
    let took = until_ran(&mut b, Instant::now(), SINGLETON_STANDBY_POLL + SLACK).await;
    assert!(took <= SINGLETON_STANDBY_POLL + SLACK, "{took:?}");
    assert_eq!(task.ticks.load(Ordering::SeqCst), 2);
    assert_eq!(a.step().await.unwrap(), Step::Standby);
    b.release().await.unwrap();
}

#[tokio::test]
async fn a_standby_takes_over_within_30_s_of_the_holders_backend_being_terminated() {
    let Some(url) = database_url() else {
        return;
    };
    let task = Slow::new();
    let holder = node_pool(&url).await;
    let pid = backend_pid(&holder).await;
    let mut a = node(&holder, &task);
    let mut b = node(&node_pool(&url).await, &task);
    assert_eq!(a.step().await.unwrap(), Step::Ran);
    assert_eq!(b.step().await.unwrap(), Step::Standby);

    let admin = node_pool(&url).await;
    let terminated: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1)")
        .bind(pid)
        .fetch_one(&admin)
        .await
        .unwrap();
    assert!(terminated);
    let took = until_ran(&mut b, Instant::now(), Duration::from_secs(30)).await;
    assert!(took <= SINGLETON_STANDBY_POLL + SLACK, "{took:?}");

    // The old holder notices at its next step and stays on standby.
    assert_eq!(a.step().await.unwrap(), Step::Standby);
    assert!(!a.is_active());
    b.release().await.unwrap();
}

/// Runs `docker` with `args`; the trimmed stdout on success.
fn docker(args: &[&str]) -> Option<String> {
    let out = Command::new("docker").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Whether a missing Docker fails the blackhole tests instead of skipping them.
fn docker_required() -> bool {
    let set = |name| std::env::var_os(name).is_some();
    set("RUSTDRIVE_TEST_REQUIRE_DOCKER")
        || (set("RUSTDRIVE_REQUIRE_DATABASE") && set("GITHUB_ACTIONS"))
}

/// Whether the blackhole tests can run: a test database and Docker. Prints a `skipping` line
/// when they cannot, and panics instead when Docker is required.
fn blackhole_available() -> bool {
    if database_url().is_none() {
        return false;
    }
    if docker(&["info"]).is_some() {
        return true;
    }
    assert!(
        !docker_required(),
        "Docker is required (RUSTDRIVE_TEST_REQUIRE_DOCKER, or RUSTDRIVE_REQUIRE_DATABASE on \
         GitHub Actions) but `docker info` failed"
    );
    eprintln!("skipping: Docker is not available");
    false
}

/// The Postgres image pinned in `deploy/compose.yaml` (CI's and the dev stack's), read at test
/// time so a digest bump there cannot leave a stale copy here. Its `BusyBox` `nc` is the relay.
fn postgres_image() -> String {
    let compose = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../deploy/compose.yaml");
    let text = std::fs::read_to_string(compose).expect("read deploy/compose.yaml");
    let image = text
        .lines()
        .filter_map(|line| line.trim().strip_prefix("image: "))
        .find(|image| image.starts_with("postgres:"))
        .expect("a postgres image in deploy/compose.yaml");
    assert!(image.contains("@sha256:"), "{image} is pinned by digest");
    image.to_owned()
}

/// A throwaway Postgres container and a relay container in front of it, on their own network.
/// Everything is removed on drop.
struct Blackhole {
    network: String,
    postgres: String,
    relay: String,
}

impl Blackhole {
    fn start() -> Self {
        let id = Uuid::new_v4().simple().to_string();
        let lab = Self {
            network: format!("rustdrive-p7-blackhole-{id}"),
            postgres: format!("rustdrive-p7-blackhole-pg-{id}"),
            relay: format!("rustdrive-p7-blackhole-relay-{id}"),
        };
        let image = postgres_image();
        docker(&["network", "create", &lab.network]).expect("docker network create");
        let net = format!("--network={}", lab.network);
        docker(&[
            "run",
            "-d",
            "--name",
            &lab.postgres,
            &net,
            "-p",
            "127.0.0.1::5432",
            "-e",
            "POSTGRES_HOST_AUTH_METHOD=trust",
            &image,
        ])
        .expect("start the Postgres container");
        // `BusyBox` nc: one `nc` to Postgres per accepted connection.
        docker(&[
            "run",
            "-d",
            "--name",
            &lab.relay,
            &net,
            "-p",
            "127.0.0.1::6432",
            "--entrypoint",
            "nc",
            &image,
            "-lk",
            "-p",
            "6432",
            "-e",
            "nc",
            &lab.postgres,
            "5432",
        ])
        .expect("start the relay container");
        lab
    }

    fn url(container: &str, port: &str) -> String {
        let mapped = docker(&["port", container, port]).expect("docker port");
        let first = mapped.lines().next().unwrap_or_default();
        let (_, host_port) = first.rsplit_once(':').expect("host:port");
        format!("postgres://postgres@127.0.0.1:{host_port}/postgres")
    }

    fn direct_url(&self) -> String {
        Self::url(&self.postgres, "5432/tcp")
    }

    fn relayed_url(&self) -> String {
        Self::url(&self.relay, "6432/tcp")
    }

    /// Cuts the relay off the network: its packets to and from Postgres are dropped, and
    /// nothing answers Postgres' keepalive probes or acknowledges its data.
    fn cut(&self) {
        docker(&["network", "disconnect", &self.network, &self.relay])
            .expect("docker network disconnect");
    }
}

impl Drop for Blackhole {
    fn drop(&mut self) {
        let _ = docker(&["rm", "-f", &self.relay, &self.postgres]);
        let _ = docker(&["network", "rm", &self.network]);
    }
}

/// Connects once the server accepts connections (the image restarts Postgres after initdb).
async fn ready_pool(url: &str) -> PgPool {
    let since = Instant::now();
    loop {
        if let Ok(pool) = PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_secs(5))
            .connect(url)
            .await
        {
            return pool;
        }
        assert!(since.elapsed() < Duration::from_secs(90), "{url} not ready");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// How long until `pid`'s session is gone, polled through `admin`.
async fn session_gone(admin: PgPool, pid: i32, since: Instant) -> Duration {
    loop {
        let alive: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE pid = $1)")
                .bind(pid)
                .fetch_one(&admin)
                .await
                .unwrap();
        if !alive {
            return since.elapsed();
        }
        assert!(since.elapsed() < Duration::from_secs(60), "session kept");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Whether the server writes to the holder after the cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AfterCut {
    /// Nothing: keepalive probes go unanswered, and `tcp_keepalives_*` end the session.
    Idle,
    /// A notification the holder listens for: Linux sends no keepalive probes while data is
    /// unacknowledged and retransmits it for about 15 minutes (`tcp_retries2`), so only
    /// `tcp_user_timeout` ends the session in time.
    DataInFlight,
}

/// The holder's pool, through the relay, with its session listening on [`IN_FLIGHT_CHANNEL`].
async fn listening_holder(lab: &Blackhole) -> (PgPool, i32) {
    let holder = ready_pool(&lab.relayed_url()).await;
    let pid = backend_pid(&holder).await;
    sqlx::query(sqlx::AssertSqlSafe(format!("LISTEN {IN_FLIGHT_CHANNEL}")))
        .execute(&holder)
        .await
        .unwrap();
    (holder, pid)
}

/// Cuts the relay and, for [`AfterCut::DataInFlight`], sends the holder a notification.
async fn cut(lab: &Blackhole, admin: &PgPool, after_cut: AfterCut) {
    lab.cut();
    if after_cut == AfterCut::DataInFlight {
        sqlx::query(sqlx::AssertSqlSafe(format!("NOTIFY {IN_FLIGHT_CHANNEL}")))
            .execute(admin)
            .await
            .unwrap();
    }
}

/// Checks how long after the cut the holder's session ended (`gone`) and the standby ran (`took`).
fn assert_cut_off_in_time(gone: Duration, took: Duration) {
    // The OS defaults (about two hours idle, about 15 minutes with data in flight) would keep
    // the session: the lock session's settings end it after about 20 s.
    assert!(
        gone <= Duration::from_secs(20) + 2 * SLACK,
        "session ended after {gone:?}"
    );
    // 20 s plus at most one 10 s standby poll: the budget has no margin when the session ends
    // just after a poll, so allow for the Docker CLI and probe scheduling.
    assert!(
        took <= Duration::from_secs(30) + 2 * SLACK,
        "taken over after {took:?}"
    );
}

/// A holder takes the lock through the relay, the relay is cut, and a standby connected directly
/// must take over within 30 s.
async fn blackholed_takeover(after_cut: AfterCut) {
    let lab = Blackhole::start();
    let admin = ready_pool(&lab.direct_url()).await;
    // The blackhole server runs Linux: all four settings, `tcp_user_timeout` included.
    assert_lock_session_settings(&lab.direct_url()).await;
    let (holder, pid) = listening_holder(&lab).await;
    let task = Slow::new();
    let mut a = node(&holder, &task);
    let mut b = node(&node_pool(&lab.direct_url()).await, &task);
    assert_eq!(a.step().await.unwrap(), Step::Ran);
    assert_eq!(b.step().await.unwrap(), Step::Standby);

    let since = Instant::now();
    cut(&lab, &admin, after_cut).await;
    let gone = tokio::spawn(session_gone(admin, pid, since));
    let took = until_ran(&mut b, since, Duration::from_secs(45)).await;
    let gone = gone.await.unwrap();
    eprintln!(
        "blackholed holder ({after_cut:?}): session ended after {gone:?}, taken over after {took:?}"
    );
    assert_cut_off_in_time(gone, took);
    assert_eq!(task.ticks.load(Ordering::SeqCst), 2);

    // The cut-off holder fences itself: its check times out and it drops the lock.
    let _ = a.step().await;
    assert!(!a.is_active());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_standby_takes_over_within_30_s_when_the_holders_connection_is_blackholed() {
    if blackhole_available() {
        blackholed_takeover(AfterCut::Idle).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_standby_takes_over_within_30_s_when_data_to_the_blackholed_holder_is_in_flight() {
    if blackhole_available() {
        blackholed_takeover(AfterCut::DataInFlight).await;
    }
}
