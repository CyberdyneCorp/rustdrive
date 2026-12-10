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
use rustdrive_application::jobs::SingletonRunner;
use rustdrive_application::usecases::changes::watch::WatchHub;
use rustdrive_http::metrics_layer::ServedRole;
use rustdrive_http::{ApiState, PrometheusHandle};
use rustdrive_postgres::Database;
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};
use tracing::Instrument;

use crate::config::Config;
use crate::health::NodeProbes;
use crate::roles::{Role, RoleSet};
use crate::wiring;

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

/// Refuses to start on an outdated schema, unless told to migrate. An unreachable database does
/// not stop startup: `/readyz` reports it, and the probe re-checks the schema once it is back.
#[allow(
    clippy::cognitive_complexity,
    reason = "clippy counts expanded tracing macros; SonarSource cognitive complexity is 3"
)]
async fn check_schema(db: &Database, migrate_on_start: bool) -> anyhow::Result<()> {
    if migrate_on_start {
        let applied = db.migrate().await.context("migrate on start")?;
        tracing::info!(?applied, "migrations applied on start");
        return Ok(());
    }
    let status = match db.status().await {
        Ok(status) => status,
        Err(err) => {
            tracing::warn!(error = %err, "database unreachable at startup; schema not checked yet");
            return Ok(());
        }
    };
    if !status.is_current() {
        bail!(
            "database schema is behind this binary (pending migrations {:?}); run `rustdrive migrate`",
            status.pending
        );
    }
    Ok(())
}

type RoleTasks = JoinSet<anyhow::Result<()>>;

pub async fn serve(config: Config, roles: RoleSet, migrate_on_start: bool) -> anyhow::Result<()> {
    roles.ensure_available()?;
    config.validate_for(&roles)?;
    let db = open_database(&config, &roles, migrate_on_start).await?;

    let (stop_tx, stop_rx) = watch::channel(false);
    let lifecycle = Lifecycle {
        draining: Arc::new(AtomicBool::new(false)),
        stop: stop_rx,
    };
    let mut probes = NodeProbes::new(&config, &roles, db.as_ref())?;
    if db.is_some() {
        add_catalog_probe(&config, &roles, &mut probes)?;
    }
    // The recorder first, so the roles' metrics are recorded from the start.
    let recorder = rustdrive_http::metrics::install_recorder().map_err(|e| anyhow!(e))?;
    register_role_metrics(&roles);
    let mut tasks = match &db {
        Some(db) => start_roles(&config, &roles, db, &mut probes, &lifecycle).await?,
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

/// With a catalog database of its own, every role that reaches a database depends on it: the
/// rate limits and the IPFS heartbeats live there.
fn add_catalog_probe(
    config: &Config,
    roles: &RoleSet,
    probes: &mut NodeProbes,
) -> anyhow::Result<()> {
    let Some(catalog) = wiring::catalog::probe(config)? else {
        return Ok(());
    };
    for role in roles.iter().filter(|role| *role != Role::Hooks) {
        probes.add(role, catalog.clone());
    }
    Ok(())
}

/// The database, checked or migrated. The hooks role alone holds none (decision C14 of
/// phase 5).
async fn open_database(
    config: &Config,
    roles: &RoleSet,
    migrate_on_start: bool,
) -> anyhow::Result<Option<Database>> {
    if roles.iter().all(|role| role == Role::Hooks) {
        return Ok(None);
    }
    let db = wiring::postgres::database(config)?;
    // The catalog first, as `rustdrive migrate` does (T13).
    wiring::catalog::check(config, migrate_on_start).await?;
    check_schema(&db, migrate_on_start).await?;
    wiring::postgres::export_pool_metrics(&db, "primary");
    Ok(Some(db))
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
    db: &Database,
    probes: &mut NodeProbes,
    lifecycle: &Lifecycle,
) -> anyhow::Result<RoleTasks> {
    let mut tasks = JoinSet::new();
    for role in roles.iter() {
        let span = tracing::info_span!("role", role = role.name());
        match role {
            Role::Api => {
                let health = health_state(config, probes.of(role), &lifecycle.draining);
                let fut = run_api(config, db.clone(), health, lifecycle.clone()).await?;
                tasks.spawn(fut.instrument(span));
            }
            Role::Worker => {
                let fut = run_worker(config, db, probes, lifecycle.clone())?;
                tasks.spawn(fut.instrument(span));
            }
            Role::S3 => {
                let stopped = lifecycle.clone().stopped();
                let fut = crate::protocols::run_s3(config, db, stopped).await?;
                tasks.spawn(fut.instrument(span));
            }
            Role::Dav => {
                let stopped = lifecycle.clone().stopped();
                let fut = crate::protocols::run_dav(config, db, stopped).await?;
                tasks.spawn(fut.instrument(span));
            }
            Role::Mcp => {
                let stop = lifecycle.clone().stopped();
                let health = health_state(config, probes.of(role), &lifecycle.draining);
                let fut = crate::mcp::run_mcp(config, db.clone(), health, stop).await?;
                tasks.spawn(fut.instrument(span));
            }
            Role::Sites => {
                let stop = lifecycle.clone().stopped();
                let health = health_state(config, probes.of(role), &lifecycle.draining);
                let fut = crate::sites::run_sites(config, db.clone(), health, stop).await?;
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
fn end_streams_at_stop(hub: WatchHub, lifecycle: Lifecycle) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        lifecycle.stopped().await;
        hub.shutdown();
    })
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
    db: Database,
    health: ApiState,
    lifecycle: Lifecycle,
) -> anyhow::Result<impl Future<Output = anyhow::Result<()>> + Send + 'static> {
    let blob = Arc::new(wiring::blob::blob_store(config)?);
    let app = wiring::app_state(config, &db, blob)?;
    let bus = wiring::event_bus::event_bus(&db);
    let hub = WatchHub::new(bus, config.changes.watch_settings());
    end_streams_at_stop(hub.clone(), lifecycle.clone());
    let listener = tokio::net::TcpListener::bind(config.api.listen)
        .await
        .with_context(|| format!("bind api listener on {}", config.api.listen))?;
    tracing::info!(addr = %config.api.listen, "api listening");
    let page_tokens = wiring::conventions::page_tokens(config)?;
    let cors = rustdrive_http::cors::layer(&config.cors_origins()?);
    let trusted_proxies = config.trusted_proxies()?;
    let app = rustdrive_http::router_with_page_tokens(health, app, page_tokens);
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
    let app = rustdrive_http::watch::layer(app, hub);
    let app = rustdrive_http::egress::layer(app, wiring::egress::egress_client(config));
    let app = rustdrive_http::publishing::layer(app, wiring::publishing::publishing(config)?);
    let app = rustdrive_http::consistency::layer(app, wiring::replica::wal_positions(&db));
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
/// audit chain writer (decision A3), a singleton of its own (`audit.writer`).
///
/// With IPFS on, adds the worker's `ipfs` readiness probe to `probes`: it fails while the
/// heartbeat holds IPFS work back.
fn run_worker(
    config: &Config,
    db: &Database,
    probes: &mut NodeProbes,
    lifecycle: Lifecycle,
) -> anyhow::Result<impl Future<Output = anyhow::Result<()>> + Send + 'static> {
    let runner = Arc::new(wiring::jobs::runner(config, db)?);
    wiring::jobs::export_metrics(&runner, db);
    let lock = wiring::jobs::singleton_lock(config, runner.registry().singletons().len())?;
    let settings = wiring::jobs::loop_settings(config);
    let writer = wiring::audit::WriterTask {
        writer: wiring::audit::audit_writer(config, lock.clone(), wiring::kms::kms(config))
            .context("audit chain writer")?,
        interval: Duration::from_millis(config.jobs.poll_interval_ms),
    };
    let writer = SingletonRunner::new(lock.clone(), Arc::new(writer));
    let worker_id = &runner.settings().worker_id;
    let catalog = wiring::catalog::catalog(config)?;
    let ipfs_heartbeat = wiring::ipfs_node::IpfsHeartbeatLoop::new(config, &catalog, worker_id);
    let hold = ipfs_heartbeat.as_ref().map_or_else(
        crate::worker::Hold::none,
        wiring::ipfs_node::IpfsHeartbeatLoop::hold,
    );
    if let Some(beat) = &ipfs_heartbeat {
        probes.add(Role::Worker, Arc::new(beat.readiness_probe()));
    }
    tracing::info!(
        worker = %runner.settings().worker_id,
        kinds = runner.registry().limits().len(),
        singletons = runner.registry().singletons().len(),
        "worker started"
    );
    Ok(async move {
        let stop = lifecycle.stop;
        tokio::join!(
            crate::worker::run(runner, lock, settings, hold, stop.clone()),
            wiring::ipfs_node::run_heartbeat(ipfs_heartbeat.as_ref(), stop.clone()),
            crate::worker::run_singleton(writer, crate::worker::Hold::none(), stop),
        );
        // Only once the drained jobs are done: a draining worker still counts.
        wiring::ipfs_node::forget_heartbeat(ipfs_heartbeat.as_ref()).await;
        Ok(())
    })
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
        let task = end_streams_at_stop(hub, lifecycle);

        stop_tx.send(true).unwrap();
        let end = tokio::time::timeout(Duration::from_secs(2), stream.next()).await;
        assert!(end.expect("ended at once").is_none());
        task.await.unwrap();
    }
}
