//! `serve`: starts the selected roles and coordinates shutdown.
//!
//! Every role reports readiness on the observability listener (`observability.metrics_addr`,
//! decision S10 of phase 7): `/healthz` and `/readyz` there run the probes of every role of
//! the process (`crate::health`). The api and mcp roles also answer them on their own listener.
//!
//! On SIGTERM or SIGINT: `/readyz` turns 503 at once, the listeners keep serving for
//! `shutdown.readiness_grace_seconds` so load balancers stop routing here, then they stop
//! accepting and in-flight work gets up to `shutdown.drain_seconds` to finish.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use rustdrive_application::HealthProbe;
use rustdrive_application::jobs::{SingletonRunner, SingletonTask};
use rustdrive_application::ports::BlobStore;
use rustdrive_application::usecases::changes::watch::WatchHub;
use rustdrive_http::metrics_layer::ServedRole;
use rustdrive_http::watch::ShardHubs;
use rustdrive_http::{ApiState, PrometheusHandle};
use rustdrive_postgres::Database;
use rustdrive_postgres::catalog::CatalogDb;
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};
use tracing::Instrument;

use crate::config::Config;
use crate::health::NodeProbes;
use crate::roles::{Role, RoleSet};
use crate::wiring;
use crate::wiring::postgres::{NodeShards, ServedShard};
use crate::wiring::routing::NodeRouting;
use crate::worker::ShardRuntime;

/// Shared shutdown state.
#[derive(Debug, Clone)]
struct Lifecycle {
    draining: Arc<AtomicBool>,
    stop: watch::Receiver<bool>,
}

impl Lifecycle {
    async fn stopped(mut self) {
        let _ = self.stop.wait_for(|stopped| *stopped).await;
    }
}

type RoleTasks = JoinSet<anyhow::Result<()>>;

pub async fn serve(config: Config, roles: RoleSet, migrate_on_start: bool) -> anyhow::Result<()> {
    roles.ensure_available()?;
    config.validate_for(&roles)?;
    crate::thumbnails::log_startup(&roles);
    let shards = open_shards(&config, &roles, migrate_on_start).await?;

    let (stop_tx, stop_rx) = watch::channel(false);
    let lifecycle = Lifecycle {
        draining: Arc::new(AtomicBool::new(false)),
        stop: stop_rx,
    };
    let mut probes = NodeProbes::new(&config, &roles, shards.as_ref())?;
    if let Some(shards) = shards.as_ref().filter(|s| s.catalog().is_none()) {
        // A node with several shards probes the catalog with them (`NodeShards::probes`).
        add_catalog_probe(&config, &roles, shards, &mut probes);
    }
    // The recorder first, so the roles' metrics are recorded from the start.
    let recorder = rustdrive_http::metrics::install_recorder().map_err(|e| anyhow!(e))?;
    register_role_metrics(&roles);
    let mut tasks = match &shards {
        Some(shards) => start_roles(&config, &roles, shards, &mut probes, &lifecycle).await?,
        None => JoinSet::new(),
    };
    if roles.contains(Role::Hooks) {
        start_hooks(&config, &lifecycle, &mut tasks).await?;
    }
    // The observability listener last, so its `/readyz` answers once every role listens. It
    // has a stop signal of its own, sent once the drain is over: `/readyz` answers 503 and
    // `/metrics` keeps serving until the process exits.
    let (observed_tx, observed_rx) = watch::channel(false);
    let observed = Lifecycle {
        draining: lifecycle.draining.clone(),
        stop: observed_rx,
    };
    let metrics = run_metrics(&config, recorder, probes.all(), observed).await?;
    let mut observability = tokio::spawn(metrics.instrument(tracing::info_span!("metrics")));
    wait_for_stop(&mut tasks, &mut observability).await?;
    let drained = shut_down(&config, &lifecycle, &stop_tx, tasks).await;
    let _ = observed_tx.send(true);
    let observed = observability.await.context("metrics task panicked")?;
    drained.and(observed)
}

/// On a single-shard node whose catalog has a database of its own, every role that reaches a
/// database depends on it: the rate limits and the IPFS heartbeats live there. With a database of its own, every role that reaches a database depends on it: the
/// rate limits and the IPFS heartbeats live there.
fn add_catalog_probe(
    config: &Config,
    roles: &RoleSet,
    shards: &NodeShards,
    probes: &mut NodeProbes,
) {
    let Some(catalog) = wiring::catalog::probe(config, shards.catalog_db()) else {
        return;
    };
    for role in roles.iter().filter(|role| *role != Role::Hooks) {
        probes.add(role, catalog.clone());
    }
}

/// Every shard's database and the catalog, checked or migrated (the catalog first, as
/// `rustdrive migrate` does; T13). The hooks role alone holds none (decision C14 of phase 5).
async fn open_shards(
    config: &Config,
    roles: &RoleSet,
    migrate_on_start: bool,
) -> anyhow::Result<Option<NodeShards>> {
    if roles.iter().all(|role| role == Role::Hooks) {
        return Ok(None);
    }
    let catalog = wiring::postgres::catalog(config)?;
    if migrate_on_start {
        wiring::postgres::migrate_on_start(config).await?;
    } else {
        wiring::catalog::check(&catalog).await?;
    }
    // The installation ID is read from a migrated catalog; every shard pool checks it (T13).
    let expected = wiring::postgres::expected_identity(config, &catalog).await;
    let shards = NodeShards::over(config, catalog, expected)?;
    if !migrate_on_start {
        shards.check_schema().await?;
    }
    shards.export_pool_metrics();
    Ok(Some(shards))
}

/// Starts the hooks role, which needs no database.
#[allow(
    clippy::cognitive_complexity,
    reason = "clippy counts expanded tracing macros; SonarSource cognitive complexity is 0"
)]
async fn start_hooks(
    config: &Config,
    lifecycle: &Lifecycle,
    tasks: &mut RoleTasks,
) -> anyhow::Result<()> {
    let fut = crate::hooks::run_hooks(config, lifecycle.clone().stopped()).await?;
    tasks.spawn(fut.instrument(tracing::info_span!("role", role = "hooks")));
    tracing::info!(role = "hooks", "role started");
    Ok(())
}

#[allow(
    clippy::cognitive_complexity,
    reason = "clippy counts expanded tracing macros; SonarSource cognitive complexity is 3"
)]
async fn start_roles(
    config: &Config,
    roles: &RoleSet,
    shards: &NodeShards,
    probes: &mut NodeProbes,
    lifecycle: &Lifecycle,
) -> anyhow::Result<RoleTasks> {
    let mut tasks = JoinSet::new();
    for role in roles.iter() {
        let span = tracing::info_span!("role", role = role.name());
        match role {
            Role::Api => {
                let health = health_state(config, probes.of(role), &lifecycle.draining);
                let fut = run_api(config, shards, roles, health, lifecycle.clone()).await?;
                tasks.spawn(fut.instrument(span));
            }
            Role::Worker => {
                let fut = run_worker(config, shards, probes, lifecycle.clone())?;
                tasks.spawn(fut.instrument(span));
            }
            Role::S3 => {
                let stopped = lifecycle.clone().stopped();
                let fut = crate::protocols::run_s3(config, shards, stopped).await?;
                tasks.spawn(fut.instrument(span));
            }
            Role::Dav => {
                let stopped = lifecycle.clone().stopped();
                let fut = crate::protocols::run_dav(config, shards, stopped).await?;
                tasks.spawn(fut.instrument(span));
            }
            Role::Mcp => {
                let stop = lifecycle.clone().stopped();
                let health = health_state(config, probes.of(role), &lifecycle.draining);
                let fut = crate::mcp::run_mcp(config, shards, health, stop).await?;
                tasks.spawn(fut.instrument(span));
            }
            Role::Sites => {
                let stop = lifecycle.clone().stopped();
                let health = health_state(config, probes.of(role), &lifecycle.draining);
                let fut = crate::sites::run_sites(config, shards, health, stop).await?;
                tasks.spawn(fut.instrument(span));
            }
            // Started by `serve`, with or without a database.
            Role::Hooks => continue,
        }
        tracing::info!(role = role.name(), "role started");
    }
    Ok(tasks)
}

/// Returns on SIGTERM/SIGINT. A role or the observability listener that ends before that is
/// a failure.
async fn wait_for_stop(
    tasks: &mut RoleTasks,
    observability: &mut JoinHandle<anyhow::Result<()>>,
) -> anyhow::Result<()> {
    tokio::select! {
        () = wait_for_signal() => Ok(()),
        Some(result) = tasks.join_next() => {
            result.context("role task panicked")??;
            bail!("a role stopped unexpectedly")
        }
        result = observability => {
            result.context("metrics task panicked")??;
            bail!("the observability listener stopped unexpectedly")
        }
    }
}

/// Readiness off, grace period, stop listeners, then bounded drain.
#[allow(
    clippy::cognitive_complexity,
    reason = "clippy counts expanded tracing macros; SonarSource cognitive complexity is 2"
)]
async fn shut_down(
    config: &Config,
    lifecycle: &Lifecycle,
    stop_tx: &watch::Sender<bool>,
    mut tasks: RoleTasks,
) -> anyhow::Result<()> {
    let grace = Duration::from_secs(config.shutdown.readiness_grace_seconds);
    let drain = Duration::from_secs(config.shutdown.drain_seconds);
    lifecycle.draining.store(true, Ordering::Release);
    tracing::info!(
        grace_s = grace.as_secs(),
        "stop signal received; readiness now 503"
    );
    tokio::time::sleep(grace).await;
    let _ = stop_tx.send(true);
    tracing::info!(drain_s = drain.as_secs(), "draining in-flight work");
    let all_done = async {
        while let Some(result) = tasks.join_next().await {
            result.context("role task panicked")??;
        }
        anyhow::Ok(())
    };
    tokio::time::timeout(drain, all_done)
        .await
        .map_err(|_| anyhow!("drain period of {}s ran out", drain.as_secs()))??;
    tracing::info!("shutdown complete");
    Ok(())
}

/// Ends every change stream when the listener stops accepting, so they never hold the drain.
fn end_streams_at_stop(hubs: ShardHubs, lifecycle: Lifecycle) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        lifecycle.stopped().await;
        hubs.shutdown();
    })
}

/// One change-stream hub per shard, over that shard's event bus (phase 8, T12). On a node that
/// routes through the catalog, the hubs follow placement changes, so a tenant's streams end
/// when it moves to another shard and its clients reconnect there.
fn watch_hubs(config: &Config, shards: &NodeShards, routing: &NodeRouting) -> ShardHubs {
    let settings = config.changes.watch_settings();
    let hubs = ShardHubs::new(shards.shards().iter().map(|shard| {
        let bus = wiring::event_bus::event_bus(&shard.db);
        (shard.id().clone(), WatchHub::new(bus, settings))
    }));
    if let Some(catalog) = &routing.catalog {
        let (follower, catalog) = (hubs.clone(), catalog.clone());
        wiring::routing::keep_following("change streams", move || {
            let (hubs, catalog) = (follower.clone(), catalog.clone());
            async move { hubs.follow(catalog).await }
        });
    }
    hubs
}

/// `/healthz` and `/readyz` over `probes`, 503 once `draining` is set.
fn health_state(
    config: &Config,
    probes: Vec<Arc<dyn HealthProbe>>,
    draining: &Arc<AtomicBool>,
) -> ApiState {
    ApiState {
        probes,
        draining: draining.clone(),
        probe_timeout: Duration::from_millis(config.api.probe_timeout_ms),
    }
}

async fn run_api(
    config: &Config,
    shards: &NodeShards,
    roles: &RoleSet,
    health: ApiState,
    lifecycle: Lifecycle,
) -> anyhow::Result<impl Future<Output = anyhow::Result<()>> + Send + 'static> {
    let blob: Arc<dyn BlobStore> = Arc::new(wiring::blob::blob_store(config)?);
    let routing = wiring::routing::routing(config, shards, &blob)?;
    let app = wiring::app_state(config, &routing);
    let hubs = watch_hubs(config, shards, &routing);
    end_streams_at_stop(hubs.clone(), lifecycle.clone());
    let listener = tokio::net::TcpListener::bind(config.api.listen)
        .await
        .with_context(|| format!("bind api listener on {}", config.api.listen))?;
    tracing::info!(addr = %config.api.listen, "api listening");
    let page_tokens = wiring::conventions::page_tokens(config)?;
    let cors = rustdrive_http::cors::layer(&config.cors_origins()?);
    let trusted_proxies = config.trusted_proxies()?;
    // `/v1/operator/*` only with `operator.enabled` (tui-console K11.5).
    let names = roles.iter().map(|r| r.name().to_owned()).collect();
    let operator = wiring::operator::api_services(config, shards, names);
    let app = rustdrive_http::router_with_operator(health, app, page_tokens, operator);
    // The protected-resource document `rustdrive login --server` reads (phase 4b C10).
    let id = &config.identity;
    let app = match (&id.resource_url, &id.issuer) {
        (Some(resource), Some(issuer)) => app.merge(rustdrive_http::protected_resource_router(
            resource,
            issuer,
            id.cli_client_id.clone(),
        )),
        _ => app,
    };
    let app = rustdrive_http::client_ip::layer(app, trusted_proxies);
    let app = rustdrive_http::watch::layer_shards(app, hubs);
    let app = rustdrive_http::egress::layer(app, wiring::egress::egress_client(config));
    let app = rustdrive_http::publishing::layer(app, wiring::publishing::publishing(config)?);
    let app = rustdrive_http::consistency::layer(app, wiring::replica::wal_positions(shards));
    wiring::replica::register_metrics(shards);
    let app = match cors {
        Some(cors) => app.layer(cors),
        None => app,
    };
    let app = rustdrive_http::metrics_layer::layer(app, ServedRole::Api);
    Ok(async move {
        rustdrive_http::serve(listener, app, lifecycle.stopped())
            .await
            .context("api server")
    })
}

/// The observability listener on `observability.metrics_addr`, for every role: Prometheus
/// `/metrics` (decision A10) with `/healthz` and `/readyz` over `probes` (decision S10). The
/// readiness gauges are also refreshed every [`READY_REFRESH`], so `/metrics` reports them
/// where nothing polls `/readyz`.
async fn run_metrics(
    config: &Config,
    recorder: PrometheusHandle,
    probes: Vec<Arc<dyn HealthProbe>>,
    lifecycle: Lifecycle,
) -> anyhow::Result<impl Future<Output = anyhow::Result<()>> + Send + 'static> {
    let addr = config.observability.metrics_addr;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("bind metrics listener on {addr}"))?;
    tracing::info!(%addr, "metrics listening");
    let health = health_state(config, probes, &lifecycle.draining);
    let app = rustdrive_http::observability_router(recorder, health.clone());
    Ok(async move {
        // The refresh never ends: the task ends with the server, stopped or failed.
        tokio::select! {
            served = rustdrive_http::serve(listener, app, lifecycle.stopped()) => {
                served.context("metrics server")
            }
            never = refresh_readiness(health) => match never {},
        }
    })
}

/// Exposes the series of each served role at 0 once the recorder is installed, so a node's
/// first scrape lists them before any traffic (phase 7, S12). Worker series are registered by
/// `wiring::jobs::export_metrics`, which knows the job kinds.
fn register_role_metrics(roles: &RoleSet) {
    for role in roles.iter() {
        let served = match role {
            Role::Api => ServedRole::Api,
            Role::S3 => ServedRole::S3,
            Role::Dav => ServedRole::Dav,
            Role::Mcp => ServedRole::Mcp,
            Role::Sites => ServedRole::Sites,
            Role::Worker | Role::Hooks => continue,
        };
        rustdrive_http::metrics_layer::register(served);
    }
}

/// How often the readiness gauges are refreshed without a `/readyz` request.
const READY_REFRESH: Duration = Duration::from_secs(15);

/// Runs the probes every [`READY_REFRESH`], for as long as it is polled.
async fn refresh_readiness(health: ApiState) -> std::convert::Infallible {
    loop {
        rustdrive_http::check_readiness(&health).await;
        tokio::time::sleep(READY_REFRESH).await;
    }
}

/// Runs queued jobs and singleton tasks until stopped, then drains (see `worker`), and the
/// audit chain writer (decision A3), a singleton of its own (`audit.writer`): one runtime per
/// shard the worker serves (`worker.shards`; phase 8, T11), each with its departed purge (T18),
/// and on a node with several shards the `tenants.mover` catalog singleton (T16).
///
/// With IPFS on, adds the worker's `ipfs` readiness probe to `probes`: it fails while the
/// heartbeat holds IPFS work back. The heartbeat lives in the catalog.
#[allow(
    clippy::cognitive_complexity,
    reason = "clippy counts expanded tracing macros; its SonarSource cognitive complexity is 2"
)]
fn run_worker(
    config: &Config,
    shards: &NodeShards,
    probes: &mut NodeProbes,
    lifecycle: Lifecycle,
) -> anyhow::Result<impl Future<Output = anyhow::Result<()>> + Send + 'static> {
    let served = shards.for_worker(config);
    anyhow::ensure!(!served.is_empty(), "the worker serves no shard");
    let moves = wiring::moves::WorkerMoves::new(config, shards)?;
    let runtimes = shard_runtimes(config, &served, shards.catalog_db(), &moves)?;
    let settings = wiring::jobs::loop_settings(config);
    let worker_id = runtimes[0].runner.settings().worker_id.clone();
    let catalog = moves.catalog_runtime(config, shards, &worker_id)?;
    // The heartbeats live in the catalog (T3), so workers of every shard count together.
    let ipfs_heartbeat =
        wiring::ipfs_node::IpfsHeartbeatLoop::new(config, shards.catalog_db(), &worker_id);
    let hold = ipfs_heartbeat.as_ref().map_or_else(
        crate::worker::Hold::none,
        wiring::ipfs_node::IpfsHeartbeatLoop::hold,
    );
    if let Some(beat) = &ipfs_heartbeat {
        probes.add(Role::Worker, Arc::new(beat.readiness_probe()));
    }
    let shard_ids: Vec<String> = served.iter().map(|s| s.id().to_string()).collect();
    let connections = wiring::jobs::worker_connections(config, shards);
    tracing::info!(worker = %worker_id, shards = ?shard_ids, connections, "worker started");
    Ok(async move {
        let stop = lifecycle.stop;
        // A shard runtime that fails ends the role at once (the heartbeat is dropped with it).
        let heartbeat = async {
            wiring::ipfs_node::run_heartbeat(ipfs_heartbeat.as_ref(), stop.clone()).await;
            anyhow::Ok(())
        };
        tokio::try_join!(
            crate::worker::run_shards(runtimes, catalog, settings, &hold, &stop),
            heartbeat,
        )?;
        // Only once the drained jobs are done: a draining worker still counts.
        wiring::ipfs_node::forget_heartbeat(ipfs_heartbeat.as_ref()).await;
        Ok(())
    })
}

/// The runtime of every served shard, with its metrics: the lock pools' gauges, and each
/// shard's queue gauges and outcome counters under its `shard` label (T22).
fn shard_runtimes(
    config: &Config,
    served: &[&ServedShard],
    catalog: &CatalogDb,
    moves: &wiring::moves::WorkerMoves,
) -> anyhow::Result<Vec<ShardRuntime>> {
    let mut runtimes = Vec::new();
    let mut lock_pools = Vec::new();
    for shard in served {
        let (runtime, pool) = shard_runtime(config, shard, catalog, moves)?;
        wiring::jobs::export_metrics(&runtime.runner, &shard.db);
        runtimes.push(runtime);
        lock_pools.push(pool);
    }
    wiring::postgres::export_pool_metrics(lock_pools, "lock");
    Ok(runtimes)
}

/// `shard`'s job runner, singleton locks, audit chain writer, departed purge and (with several
/// shards) replication janitor, and its lock pool (for the pool metrics). The catalog's ports use the process's pool `catalog`.
fn shard_runtime(
    config: &Config,
    shard: &ServedShard,
    catalog: &CatalogDb,
    moves: &wiring::moves::WorkerMoves,
) -> anyhow::Result<(ShardRuntime, Database)> {
    let automatic = wiring::retention::automatic(config, &shard.db);
    let runner = wiring::jobs::runner(config, &shard.db, catalog, &automatic)?
        .with_shard(shard.id().clone());
    wiring::retention::export_metrics(automatic);
    let runner = Arc::new(runner);
    let purge = moves.departed_purge(shard.id());
    let janitor = moves.replication_janitor(shard.id());
    // The departed purge, the replication janitor and the audit writer are in the lock pool's
    // headroom.
    let registered = runner.registry().singletons().len();
    let (lock, pool) = wiring::jobs::singleton_lock(config, shard, registered)?;
    let kms = wiring::kms::kms(config);
    let writer = wiring::audit::WriterTask {
        writer: wiring::audit::audit_writer(config, shard, lock.clone(), kms)
            .with_context(|| format!("audit chain writer of shard {}", shard.id()))?,
        interval: Duration::from_millis(config.jobs.poll_interval_ms),
    };
    let own: Vec<SingletonRunner> = [Arc::new(writer) as Arc<dyn SingletonTask>, purge]
        .into_iter()
        .chain(janitor)
        .map(|task| SingletonRunner::new(lock.clone(), task).with_shard(Some(shard.id().clone())))
        .collect();
    let runtime = ShardRuntime {
        shard: shard.id().clone(),
        runner,
        lock,
        singletons: own,
    };
    Ok((runtime, pool))
}

async fn wait_for_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).expect("install SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_application::fakes::{FakeEventBus, FakeWorld};
    use rustdrive_application::usecases::changes::watch::{WatchRequest, WatchSettings};

    use super::*;

    #[tokio::test]
    async fn the_stop_signal_ends_open_change_streams() {
        use futures::StreamExt;

        let world = FakeWorld::new();
        let hub = WatchHub::new(Arc::new(FakeEventBus::default()), WatchSettings::default());
        let (stop_tx, stop) = watch::channel(false);
        let lifecycle = Lifecycle {
            draining: Arc::new(AtomicBool::new(false)),
            stop,
        };
        let services = Arc::new(world.services.clone());
        let open = hub.open(services, world.ctx("alice"), WatchRequest::default());
        let mut stream = open.await.unwrap();
        let task = end_streams_at_stop(ShardHubs::single(hub), lifecycle);

        stop_tx.send(true).unwrap();
        let end = tokio::time::timeout(Duration::from_secs(2), stream.next()).await;
        assert!(end.expect("ended at once").is_none());
        task.await.unwrap();
    }
}
