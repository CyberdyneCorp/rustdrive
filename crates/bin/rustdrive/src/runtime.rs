//! `serve`: starts the selected roles and coordinates shutdown.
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
use rustdrive_application::metrics::{Interface, register_interfaces};
use rustdrive_application::usecases::changes::watch::WatchHub;
use rustdrive_auth_pyloros::DiscoveryProbe;
use rustdrive_http::ApiState;
use rustdrive_http::metrics_layer::ServedRole;
use rustdrive_postgres::Database;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tracing::Instrument;

use crate::config::Config;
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
    // Metrics first, so the endpoint is up by the time the roles report ready.
    let metrics = run_metrics(&config, lifecycle.clone()).await?;
    register_role_metrics(&roles);
    let mut tasks = match &db {
        Some(db) => start_roles(&config, &roles, db, &lifecycle).await?,
        None => JoinSet::new(),
    };
    if roles.contains(Role::Hooks) {
        start_hooks(&config, &lifecycle, &mut tasks).await?;
    }
    tasks.spawn(metrics.instrument(tracing::info_span!("metrics")));
    wait_for_stop(&mut tasks).await?;
    shut_down(&config, &lifecycle, &stop_tx, tasks).await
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
    lifecycle: &Lifecycle,
) -> anyhow::Result<RoleTasks> {
    let mut tasks = JoinSet::new();
    for role in roles.iter() {
        let span = tracing::info_span!("role", role = role.name());
        match role {
            Role::Api => {
                let fut = run_api(config, db.clone(), lifecycle.clone()).await?;
                tasks.spawn(fut.instrument(span));
            }
            Role::Worker => {
                let fut = run_worker(config, db, lifecycle.clone())?;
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
                let draining = lifecycle.draining.clone();
                let fut = crate::mcp::run_mcp(config, db.clone(), draining, stop).await?;
                tasks.spawn(fut.instrument(span));
            }
            Role::Sites => {
                let stop = lifecycle.clone().stopped();
                let draining = lifecycle.draining.clone();
                let fut = crate::sites::run_sites(config, db.clone(), draining, stop).await?;
                tasks.spawn(fut.instrument(span));
            }
            // Started by `serve`, with or without a database.
            Role::Hooks => continue,
        }
        tracing::info!(role = role.name(), "role started");
    }
    Ok(tasks)
}

/// Returns on SIGTERM/SIGINT. A role that ends before that is a failure.
async fn wait_for_stop(tasks: &mut RoleTasks) -> anyhow::Result<()> {
    tokio::select! {
        () = wait_for_signal() => Ok(()),
        Some(result) = tasks.join_next() => {
            result.context("role task panicked")??;
            bail!("a role stopped unexpectedly")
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

async fn run_api(
    config: &Config,
    db: Database,
    lifecycle: Lifecycle,
) -> anyhow::Result<impl Future<Output = anyhow::Result<()>> + Send + 'static> {
    let blob = Arc::new(wiring::blob::blob_store(config)?);
    let issuer = config.identity.issuer.as_deref().unwrap_or_default();
    let identity = DiscoveryProbe::new(issuer).context("identity probe")?;
    let app = wiring::app_state(config, &db, blob.clone())?;
    let bus = wiring::event_bus::event_bus(&db);
    let hub = WatchHub::new(bus, config.changes.watch_settings());
    end_streams_at_stop(hub.clone(), lifecycle.clone());
    let mut probes: Vec<Arc<dyn HealthProbe>> =
        vec![Arc::new(db.clone()), blob, Arc::new(identity)];
    probes.extend(wiring::ipfs_node::readiness_probe(config, &db).map(|p| Arc::new(p) as _));
    let health = ApiState {
        probes,
        draining: lifecycle.draining.clone(),
        probe_timeout: Duration::from_millis(config.api.probe_timeout_ms),
    };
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

/// Prometheus `/metrics` on `observability.metrics_addr`, for every role (decision A10).
async fn run_metrics(
    config: &Config,
    lifecycle: Lifecycle,
) -> anyhow::Result<impl Future<Output = anyhow::Result<()>> + Send + 'static> {
    let handle = rustdrive_http::metrics::install_recorder().map_err(|e| anyhow!(e))?;
    let addr = config.observability.metrics_addr;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("bind metrics listener on {addr}"))?;
    tracing::info!(%addr, "metrics listening");
    let app = rustdrive_http::metrics::router(handle);
    Ok(async move {
        rustdrive_http::serve(listener, app, lifecycle.stopped())
            .await
            .context("metrics server")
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
            Role::Sites => {
                register_interfaces(&[Interface::Sites]);
                continue;
            }
            Role::Worker | Role::Hooks => continue,
        };
        rustdrive_http::metrics_layer::register(served);
    }
}

/// Runs queued jobs and singleton tasks until stopped, then drains (see `worker`), and the
/// audit chain writer (decision A3), a singleton of its own (`audit.writer`).
fn run_worker(
    config: &Config,
    db: &Database,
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
    let ipfs_heartbeat = wiring::ipfs_node::IpfsHeartbeatLoop::new(config, db, worker_id);
    let hold = ipfs_heartbeat.as_ref().map_or_else(
        crate::worker::Hold::none,
        wiring::ipfs_node::IpfsHeartbeatLoop::hold,
    );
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
