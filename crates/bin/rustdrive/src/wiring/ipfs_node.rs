//! How this node reaches IPFS (phase 6, decisions C7 and C9; W2-IPFS-NODE): the `IpfsPort`
//! of `ipfs.mode`, the Pinning Service API client, the worker heartbeat and the `ipfs`
//! readiness probe. `wiring/publishing.rs` hands the ports to the use cases.

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::ports::{IpfsPort, RemotePinningPort};
use rustdrive_domain::IpfsMode as NodeMode;
use rustdrive_ipfs_kubo::{
    ClusterIpfs, ClusterSettings, KuboIpfs, KuboSettings, NoIpfsEndpoint, RemotePinningClient,
};
use rustdrive_postgres::{
    Database, HEARTBEAT_INTERVAL, IpfsHeartbeat, IpfsTopologyProbe, PgIpfsHeartbeats,
};
use secrecy::ExposeSecret;
use tokio::sync::watch;

use crate::config::{Config, IpfsConfig, IpfsMode};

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

/// The worker's IPFS heartbeat (decision C7, task 2.5): beats every 15 s while IPFS is on,
/// logs an error naming IPFS Cluster while the sidecar rule fails, and forgets its row on
/// stop.
#[derive(Debug)]
pub struct IpfsHeartbeatLoop {
    heartbeats: PgIpfsHeartbeats,
    beat: IpfsHeartbeat,
    probe: IpfsTopologyProbe,
}

impl IpfsHeartbeatLoop {
    /// `None` when `ipfs.mode` is `off`. The node ID is the host name (`HOSTNAME`), so worker
    /// processes of one host, which share its Kubo, count once and a restart keeps the row;
    /// without it, the process's `worker_id`.
    pub fn new(config: &Config, db: &Database, worker_id: &str) -> Option<Self> {
        let hostname = std::env::var("HOSTNAME").ok();
        Self::for_node(config, db, node_id(hostname, worker_id))
    }

    fn for_node(config: &Config, db: &Database, node_id: String) -> Option<Self> {
        let mode = node_mode(config.ipfs.mode)?;
        let heartbeats = PgIpfsHeartbeats::new(db);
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
        })
    }

    /// Beats until `stop` turns true, then removes this node's row.
    pub async fn run(self, mut stop: watch::Receiver<bool>) {
        while !*stop.borrow() {
            self.tick().await;
            tokio::select! {
                () = tokio::time::sleep(HEARTBEAT_INTERVAL) => {}
                _ = stop.changed() => {}
            }
        }
        self.forget().await;
    }

    async fn forget(&self) {
        if let Err(err) = self.heartbeats.forget(&self.beat.node_id).await {
            tracing::warn!(error = %err, "forgetting the IPFS heartbeat failed");
        }
    }

    #[allow(
        clippy::cognitive_complexity,
        reason = "clippy counts expanded tracing macros; SonarSource cognitive complexity is 2"
    )]
    async fn tick(&self) {
        if let Err(err) = self.heartbeats.beat(&self.beat).await {
            tracing::warn!(error = %err, "IPFS heartbeat failed");
            return;
        }
        match self.probe.problem().await {
            Ok(None) => {}
            Ok(Some(problem)) => tracing::error!(%problem, "IPFS topology not ready"),
            Err(err) => tracing::warn!(error = %err, "reading IPFS heartbeats failed"),
        }
    }
}

/// Runs the heartbeat when IPFS is on.
pub async fn run_heartbeat(heartbeat: Option<IpfsHeartbeatLoop>, stop: watch::Receiver<bool>) {
    if let Some(heartbeat) = heartbeat {
        heartbeat.run(stop).await;
    }
}

/// The `ipfs` readiness probe of an api node in `sidecar` mode: it fails while more than one
/// worker runs (the log names IPFS Cluster). `None` in the other modes.
pub fn readiness_probe(config: &Config, db: &Database) -> Option<IpfsTopologyProbe> {
    (config.ipfs.mode == IpfsMode::Sidecar)
        .then(|| IpfsTopologyProbe::new(PgIpfsHeartbeats::new(db), NodeMode::Sidecar, None))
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

/// The endpoint a heartbeat records: the cluster in `cluster` mode, else the Kubo RPC.
fn endpoint(ipfs: &IpfsConfig) -> Option<String> {
    let url = match ipfs.mode {
        IpfsMode::Cluster => ipfs.cluster_url.as_ref(),
        _ => ipfs.rpc_url.as_ref(),
    };
    url.filter(|u| u.len() <= 2048).cloned()
}

#[cfg(test)]
mod tests {
    use rustdrive_application::ErrorCode;
    use rustdrive_postgres::DbSettings;

    use super::*;

    fn lazy_db() -> Database {
        Database::connect_lazy(&DbSettings {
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
        assert!(readiness_probe(&off, &db).is_none());

        let cluster = config(
            IpfsMode::Cluster,
            Some("http://k:5001"),
            Some("http://c:9094"),
        );
        let beat = IpfsHeartbeatLoop::for_node(&cluster, &db, "host-a".into()).unwrap();
        assert_eq!(beat.beat.mode, NodeMode::Cluster);
        assert_eq!(beat.beat.endpoint.as_deref(), Some("http://c:9094"));
        assert!(readiness_probe(&cluster, &db).is_none());

        let sidecar = config(IpfsMode::Sidecar, Some("http://k:5001"), None);
        let beat = IpfsHeartbeatLoop::for_node(&sidecar, &db, "host-a".into()).unwrap();
        assert_eq!(beat.beat.endpoint.as_deref(), Some("http://k:5001"));
        assert!(readiness_probe(&sidecar, &db).is_some());
    }

    #[test]
    fn the_node_id_is_the_host_name_else_the_worker_id() {
        assert_eq!(node_id(Some("pod-7".into()), "h:1:2"), "pod-7");
        assert_eq!(node_id(Some(String::new()), "h:1:2"), "h:1:2");
        assert_eq!(node_id(None, "h:1:2"), "h:1:2");
        assert_eq!(node_id(Some("x".repeat(200)), "w").len(), 1);
    }
}
