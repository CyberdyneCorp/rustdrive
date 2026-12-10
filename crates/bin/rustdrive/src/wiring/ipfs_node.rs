//! How this node reaches IPFS (phase 6, decisions C7 and C9; W2-IPFS-NODE): the `IpfsPort`
//! of `ipfs.mode`, the Pinning Service API client, the worker heartbeat and the `ipfs`
//! readiness probe. `wiring/publishing.rs` hands the ports to the use cases.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::ports::{IpfsPort, RemotePinningPort};
use rustdrive_application::usecases::ipfs::{pin, sweep, unpin};
use rustdrive_application::usecases::sites::{build, ipns};
use rustdrive_application::{HealthProbe, ProbeError};
use rustdrive_domain::IpfsMode as NodeMode;
use rustdrive_ipfs_kubo::{
    ClusterIpfs, ClusterSettings, KuboIpfs, KuboSettings, NoIpfsEndpoint, RemotePinningClient,
};
use rustdrive_postgres::catalog::CatalogDb;
use rustdrive_postgres::{HEARTBEAT_INTERVAL, IpfsHeartbeat, IpfsTopologyProbe, PgIpfsHeartbeats};
use secrecy::ExposeSecret;
use tokio::sync::watch;

use crate::config::{Config, IpfsConfig, IpfsMode};
use crate::worker::Hold;

/// The job kinds and singletons that use this node's IPFS: a worker holds them back while
/// the sidecar rule fails, so two sidecars never split the pin set.
pub const IPFS_WORK: [&str; 6] = [
    pin::KIND,
    unpin::KIND,
    sweep::NAME,
    build::KIND,
    ipns::UNPUBLISH_KIND,
    ipns::REPUBLISH_NAME,
];

/// The `IpfsPort` of `ipfs.mode`; `None` when it is `off`. A node with IPFS on but without
/// the endpoints of its mode (an api node: only workers need them) gets a port that answers
/// `unavailable`, so its routes still see IPFS enabled.
pub fn ipfs_port(ipfs: &IpfsConfig) -> anyhow::Result<Option<Arc<dyn IpfsPort>>> {
    if ipfs.mode == IpfsMode::Off {
        return Ok(None);
    }
    let Some(rpc_url) = ipfs.rpc_url.as_deref() else {
        return Ok(Some(Arc::new(NoIpfsEndpoint)));
    };
    let kubo = KuboSettings {
        rpc_url: rpc_url.to_owned(),
        timeout: Duration::from_secs(ipfs.timeout_seconds),
    };
    let port: Arc<dyn IpfsPort> = match (ipfs.mode, ipfs.cluster_url.as_deref()) {
        (IpfsMode::Cluster, Some(cluster_url)) => Arc::new(ClusterIpfs::new(&ClusterSettings {
            cluster_url: cluster_url.to_owned(),
            token: ipfs
                .cluster_token
                .as_ref()
                .map(|t| t.expose_secret().to_owned()),
            kubo,
        })?),
        (IpfsMode::Cluster, None) => Arc::new(NoIpfsEndpoint),
        _ => Arc::new(KuboIpfs::new(&kubo)?),
    };
    Ok(Some(port))
}

/// The Pinning Service API client over the egress guard, used after local pins; `None` when
/// `ipfs.mode` is `off`.
pub fn remote_pinning_port(config: &Config) -> Option<Arc<dyn RemotePinningPort>> {
    (config.ipfs.mode != IpfsMode::Off).then(|| {
        let egress = super::egress::egress_client(config);
        Arc::new(RemotePinningClient::new(egress)) as Arc<dyn RemotePinningPort>
    })
}

/// The worker's IPFS heartbeat (decision C7, task 2.5): beats every 15 s while IPFS is on.
/// In `sidecar` mode it also fails closed where the pins happen: until a beat finds this
/// worker the only one, its [`Hold`] keeps [`IPFS_WORK`] from running and it logs an error
/// naming IPFS Cluster. The heartbeats live in the catalog (phase 8, T3), so workers of every
/// shard count together.
#[derive(Debug)]
pub struct IpfsHeartbeatLoop {
    heartbeats: PgIpfsHeartbeats,
    beat: IpfsHeartbeat,
    probe: IpfsTopologyProbe,
    held: watch::Sender<bool>,
}

impl IpfsHeartbeatLoop {
    /// `None` when `ipfs.mode` is `off`. The node ID is the host name (`HOSTNAME`), so worker
    /// processes of one host, which share its Kubo, count once and a restart keeps the row;
    /// without it, the process's `worker_id`.
    pub fn new(config: &Config, catalog: &CatalogDb, worker_id: &str) -> Option<Self> {
        let hostname = std::env::var("HOSTNAME").ok();
        Self::for_node(config, catalog, node_id(hostname, worker_id))
    }

    fn for_node(config: &Config, catalog: &CatalogDb, node_id: String) -> Option<Self> {
        let mode = node_mode(config.ipfs.mode)?;
        let heartbeats = PgIpfsHeartbeats::on_catalog(catalog);
        let probe = IpfsTopologyProbe::new(heartbeats.clone(), mode, Some(node_id.clone()));
        let beat = IpfsHeartbeat {
            node_id,
            mode,
            endpoint: endpoint(&config.ipfs),
        };
        Some(Self {
            heartbeats,
            beat,
            probe,
            held: watch::Sender::new(mode == NodeMode::Sidecar),
        })
    }

    /// What the worker loop holds back while this node may not use its IPFS.
    pub fn hold(&self) -> Hold {
        Hold::new(&IPFS_WORK, self.held.subscribe())
    }

    /// Beats until `stop` turns true. The row stays until [`Self::forget`], so a draining
    /// worker still counts.
    pub async fn run(&self, mut stop: watch::Receiver<bool>) {
        while !*stop.borrow() {
            self.tick().await;
            tokio::select! {
                () = tokio::time::sleep(HEARTBEAT_INTERVAL) => {}
                _ = stop.changed() => {}
            }
        }
    }

    /// Removes this node's row (a clean stop).
    pub async fn forget(&self) {
        if let Err(err) = self.heartbeats.forget(&self.beat.node_id).await {
            tracing::warn!(error = %err, "forgetting the IPFS heartbeat failed");
        }
    }

    async fn tick(&self) {
        let clear = self.clear().await;
        self.held.send_replace(!clear);
    }

    /// Whether this node may use its IPFS: always in `cluster` mode; in `sidecar` mode only
    /// when its beat is recorded and no other worker was seen.
    #[allow(
        clippy::cognitive_complexity,
        reason = "clippy counts expanded tracing macros; SonarSource cognitive complexity is 2"
    )]
    async fn clear(&self) -> bool {
        let fallback = self.beat.mode != NodeMode::Sidecar;
        if let Err(err) = self.heartbeats.beat(&self.beat).await {
            tracing::warn!(error = %err, "IPFS heartbeat failed");
            return fallback;
        }
        match self.probe.problem().await {
            Ok(None) => true,
            Ok(Some(problem)) => {
                tracing::error!(%problem, "IPFS topology not ready; IPFS jobs are held");
                false
            }
            Err(err) => {
                tracing::warn!(error = %err, "reading IPFS heartbeats failed");
                fallback
            }
        }
    }
}

/// Runs the heartbeat when IPFS is on.
pub async fn run_heartbeat(heartbeat: Option<&IpfsHeartbeatLoop>, stop: watch::Receiver<bool>) {
    if let Some(heartbeat) = heartbeat {
        heartbeat.run(stop).await;
    }
}

/// Forgets the heartbeat when IPFS is on; called once the worker has drained.
pub async fn forget_heartbeat(heartbeat: Option<&IpfsHeartbeatLoop>) {
    if let Some(heartbeat) = heartbeat {
        heartbeat.forget().await;
    }
}

/// The worker's `ipfs` readiness probe (`crate::health`, decision S10 of phase 7): it fails
/// exactly while its heartbeat loop holds [`IPFS_WORK`] back (the loop's log names IPFS
/// Cluster), so readiness and the hold never disagree.
#[derive(Debug)]
pub struct HeldProbe(watch::Receiver<bool>);

impl IpfsHeartbeatLoop {
    /// This loop's readiness probe.
    pub fn readiness_probe(&self) -> HeldProbe {
        HeldProbe(self.held.subscribe())
    }
}

#[async_trait::async_trait]
impl HealthProbe for HeldProbe {
    fn name(&self) -> &'static str {
        "ipfs"
    }

    async fn check(&self) -> Result<(), ProbeError> {
        if *self.0.borrow() {
            return Err(ProbeError(
                "IPFS work is held: the IPFS topology is not ready (see the heartbeat log)".into(),
            ));
        }
        Ok(())
    }
}

fn node_id(hostname: Option<String>, worker_id: &str) -> String {
    hostname
        .filter(|h| !h.is_empty() && h.len() <= 128)
        .unwrap_or_else(|| worker_id.chars().take(128).collect())
}

fn node_mode(mode: IpfsMode) -> Option<NodeMode> {
    match mode {
        IpfsMode::Off => None,
        IpfsMode::Sidecar => Some(NodeMode::Sidecar),
        IpfsMode::Cluster => Some(NodeMode::Cluster),
    }
}

/// The endpoint a heartbeat records: the cluster in `cluster` mode, else the Kubo RPC,
/// without userinfo, query or fragment (the table is installation-wide and holds no secret).
fn endpoint(ipfs: &IpfsConfig) -> Option<String> {
    let url = match ipfs.mode {
        IpfsMode::Cluster => ipfs.cluster_url.as_deref(),
        _ => ipfs.rpc_url.as_deref(),
    };
    url.map(without_secrets).filter(|u| u.len() <= 2048)
}

/// `scheme://host[:port]/path` of `url`: credentials, query and fragment removed.
fn without_secrets(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("", url));
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let path = tail.split(['?', '#']).next().unwrap_or_default();
    if scheme.is_empty() {
        format!("{host}{path}")
    } else {
        format!("{scheme}://{host}{path}")
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_application::ErrorCode;
    use rustdrive_postgres::DbSettings;

    use super::*;

    fn lazy_db() -> CatalogDb {
        CatalogDb::connect_lazy(&DbSettings {
            url: "postgres://u:p@127.0.0.1:1/none".into(),
            max_connections: 1,
        })
        .unwrap()
    }

    fn config(mode: IpfsMode, rpc: Option<&str>, cluster: Option<&str>) -> Config {
        let mut config = Config::default();
        config.ipfs.mode = mode;
        config.ipfs.rpc_url = rpc.map(Into::into);
        config.ipfs.cluster_url = cluster.map(Into::into);
        config
    }

    async fn readiness_code(config: &Config) -> Option<ErrorCode> {
        let port = ipfs_port(&config.ipfs).unwrap()?;
        Some(port.readiness().await.unwrap_err().code())
    }

    #[tokio::test]
    async fn the_port_follows_the_mode() {
        let off = config(IpfsMode::Off, Some("http://127.0.0.1:1"), None);
        assert!(ipfs_port(&off.ipfs).unwrap().is_none());
        assert!(remote_pinning_port(&off).is_none());
        // An api node without endpoints keeps IPFS enabled; every node call is unavailable.
        let api = config(IpfsMode::Sidecar, None, None);
        assert_eq!(readiness_code(&api).await, Some(ErrorCode::Unavailable));
        assert!(remote_pinning_port(&api).is_some());
        // Unreachable nodes are unavailable too, in both modes.
        let sidecar = config(IpfsMode::Sidecar, Some("http://127.0.0.1:1"), None);
        assert_eq!(readiness_code(&sidecar).await, Some(ErrorCode::Unavailable));
        let cluster = config(
            IpfsMode::Cluster,
            Some("http://127.0.0.1:1"),
            Some("http://127.0.0.1:1"),
        );
        assert_eq!(readiness_code(&cluster).await, Some(ErrorCode::Unavailable));
        let no_cluster = config(IpfsMode::Cluster, Some("http://127.0.0.1:1"), None);
        assert_eq!(
            readiness_code(&no_cluster).await,
            Some(ErrorCode::Unavailable)
        );
    }

    #[tokio::test]
    async fn heartbeats_and_the_probe_run_only_where_they_apply() {
        let db = lazy_db();
        let off = config(IpfsMode::Off, None, None);
        assert!(IpfsHeartbeatLoop::new(&off, &db, "w1").is_none());

        let cluster = config(
            IpfsMode::Cluster,
            Some("http://k:5001"),
            Some("http://c:9094"),
        );
        let beat = IpfsHeartbeatLoop::for_node(&cluster, &db, "host-a".into()).unwrap();
        assert_eq!(beat.beat.mode, NodeMode::Cluster);
        assert_eq!(beat.beat.endpoint.as_deref(), Some("http://c:9094"));

        let sidecar = config(IpfsMode::Sidecar, Some("http://k:5001"), None);
        let beat = IpfsHeartbeatLoop::for_node(&sidecar, &db, "host-a".into()).unwrap();
        assert_eq!(beat.beat.endpoint.as_deref(), Some("http://k:5001"));
    }

    /// Readiness follows the hold: a sidecar worker is unready until a beat clears it, and
    /// again whenever the loop holds IPFS work back.
    #[tokio::test]
    async fn the_readiness_probe_fails_exactly_while_ipfs_work_is_held() {
        let sidecar = config(IpfsMode::Sidecar, Some("http://k:5001"), None);
        let beat = IpfsHeartbeatLoop::for_node(&sidecar, &lazy_db(), "host-a".into()).unwrap();
        let probe = beat.readiness_probe();
        assert_eq!(probe.name(), "ipfs");
        assert!(probe.check().await.is_err(), "held until the first beat");
        beat.held.send_replace(false);
        probe.check().await.unwrap();
        beat.held.send_replace(true);
        let err = probe.check().await.unwrap_err();
        assert!(err.0.contains("held"), "{err}");
    }

    #[test]
    fn recorded_endpoints_carry_no_credentials() {
        for (url, recorded) in [
            ("http://user:pass@kubo:5001", "http://kubo:5001"),
            (
                "https://u@cluster:9094/api/?token=x#f",
                "https://cluster:9094/api/",
            ),
            ("http://kubo:5001/", "http://kubo:5001/"),
            ("http://kubo:5001?k=v", "http://kubo:5001"),
            ("http://kubo:5001/p@th", "http://kubo:5001/p@th"),
        ] {
            assert_eq!(without_secrets(url), recorded, "{url}");
        }
        let sidecar = config(IpfsMode::Sidecar, Some("http://user:pass@k:5001"), None);
        assert_eq!(endpoint(&sidecar.ipfs).as_deref(), Some("http://k:5001"));
    }

    #[test]
    fn the_ipfs_work_names_every_ipfs_kind_and_singleton() {
        for name in ["ipfs.pin", "ipfs.unpin", "ipfs.orphan_sweep", "site.build"] {
            assert!(IPFS_WORK.contains(&name), "{name}");
        }
        assert!(IPFS_WORK.contains(&"site.unpublish"));
        assert!(IPFS_WORK.contains(&"sites.ipns_republish"));
    }

    /// A fresh database under `RUSTDRIVE_TEST_DATABASE_URL` holding a migrated catalog, dropped
    /// by `drop`.
    struct TempDb {
        db: CatalogDb,
        admin_url: String,
        name: String,
    }

    impl TempDb {
        async fn new() -> Option<Self> {
            static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
            let name = format!(
                "rd_test_ipfs_node_{}_{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            );
            psql(
                &admin_url,
                &format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"),
            );
            psql(&admin_url, &format!("CREATE DATABASE {name}"));
            let (base, _) = admin_url.rsplit_once('/').unwrap();
            let db = CatalogDb::connect_lazy(&DbSettings {
                url: format!("{base}/{name}"),
                max_connections: 2,
            })
            .unwrap();
            db.migrate().await.unwrap();
            Some(Self {
                db,
                admin_url,
                name,
            })
        }

        async fn drop(self) {
            self.db.pool().close().await;
            let sql = format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.name);
            psql(&self.admin_url, &sql);
        }
    }

    fn psql(url: &str, sql: &str) {
        let status = std::process::Command::new("psql")
            .args([url, "-q", "-c", sql])
            .status()
            .expect("psql is needed");
        assert!(status.success(), "{sql}");
    }

    async fn seen(db: &CatalogDb) -> Vec<IpfsHeartbeat> {
        let heartbeats = PgIpfsHeartbeats::on_catalog(db);
        heartbeats
            .seen_within(rustdrive_postgres::SEEN_WINDOW)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_second_sidecar_worker_holds_its_ipfs_work_and_a_stopped_one_forgets_its_row() {
        let Some(t) = TempDb::new().await else {
            return;
        };
        let sidecar = config(IpfsMode::Sidecar, Some("http://u:secret@k:5001"), None);
        let first = IpfsHeartbeatLoop::for_node(&sidecar, &t.db, "host-a".into()).unwrap();
        let first_hold = first.hold();
        assert!(
            !first_hold.admits(pin::KIND),
            "held until a beat finds it alone"
        );
        first.tick().await;
        assert!(first_hold.admits(pin::KIND));

        // A second sidecar worker: neither runs IPFS work, other jobs still run.
        let second = IpfsHeartbeatLoop::for_node(&sidecar, &t.db, "host-b".into()).unwrap();
        let second_hold = second.hold();
        second.tick().await;
        assert!(!second_hold.admits(pin::KIND));
        assert!(!second_hold.admits(build::KIND));
        assert!(second_hold.admits("trash.purge"));
        first.tick().await;
        assert!(!first_hold.admits(sweep::NAME));

        // The second stops: its loop ends on stop, the row goes once it is forgotten.
        let (stop_tx, stop) = watch::channel(false);
        let stopper = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            stop_tx.send(true).unwrap();
        };
        tokio::join!(run_heartbeat(Some(&second), stop), stopper);
        assert_eq!(seen(&t.db).await.len(), 2, "kept while draining");
        forget_heartbeat(Some(&second)).await;
        let rows = seen(&t.db).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].node_id, "host-a");
        assert_eq!(rows[0].endpoint.as_deref(), Some("http://k:5001"));
        first.tick().await;
        assert!(first_hold.admits(pin::KIND), "alone again");

        // Cluster mode never holds.
        let cluster = config(
            IpfsMode::Cluster,
            Some("http://k:5001"),
            Some("http://c:9094"),
        );
        let node = IpfsHeartbeatLoop::for_node(&cluster, &t.db, "host-c".into()).unwrap();
        assert!(node.hold().admits(pin::KIND));
        node.tick().await;
        assert!(node.hold().admits(pin::KIND));
        t.drop().await;
    }

    #[test]
    fn the_node_id_is_the_host_name_else_the_worker_id() {
        assert_eq!(node_id(Some("pod-7".into()), "h:1:2"), "pod-7");
        assert_eq!(node_id(Some(String::new()), "h:1:2"), "h:1:2");
        assert_eq!(node_id(None, "h:1:2"), "h:1:2");
        assert_eq!(node_id(Some("x".repeat(200)), "w").len(), 1);
    }
}
