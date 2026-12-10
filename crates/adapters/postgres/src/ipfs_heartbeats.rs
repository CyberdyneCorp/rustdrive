//! Worker IPFS heartbeats and the multi-node readiness rule (phase 6, decision C7, task 2.5).
//!
//! Every worker with IPFS enabled upserts its row of `ipfs_worker_heartbeats` every
//! [`HEARTBEAT_INTERVAL`]. A Kubo sidecar holds the pin set of one node only, so in `sidecar`
//! mode readiness fails while more than one worker was seen within [`SEEN_WINDOW`]: several
//! nodes need IPFS Cluster, whose pin set is replicated. The database clock times both the
//! beat and the check, so clock skew between nodes does not matter. The table is
//! installation-wide (no tenant) and holds no secret, so it lives in the catalog (phase 8
//! decision T3, catalog migration 1152, with the definition of the shard's 0900, which shard
//! migration 1210 drops in phase 9): workers of every shard count together. The queries are
//! checked at run time, not by `sqlx::query!`, as the rest of the catalog's: the offline query
//! cache is built against a shard database, which has no such table since 1210.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use rustdrive_application::{AppError, HealthProbe, ProbeError};
use rustdrive_domain::IpfsMode;
use sqlx::PgPool;

use crate::Database;
use crate::catalog::CatalogDb;
use crate::error::db_err;

/// How often a worker beats.
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
/// How long a beat counts as a running worker.
pub const SEEN_WINDOW: Duration = Duration::from_secs(60);
/// Rows of workers gone this long are deleted by the next beat of any worker.
const FORGET_AFTER: Duration = Duration::from_hours(24);

/// One worker as its last beat described it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpfsHeartbeat {
    pub node_id: String,
    pub mode: IpfsMode,
    pub endpoint: Option<String>,
}

/// The catalog's `ipfs_worker_heartbeats`.
#[derive(Debug, Clone)]
pub struct PgIpfsHeartbeats {
    pool: PgPool,
}

impl PgIpfsHeartbeats {
    /// The heartbeats in `catalog`, the catalog every worker of the installation reaches.
    pub fn on_catalog(catalog: &CatalogDb) -> Self {
        Self {
            pool: catalog.pool().clone(),
        }
    }

    /// The heartbeats of a single-database installation: the catalog schema inside `db`'s
    /// database ([`CatalogDb::within`]).
    pub fn new(db: &Database) -> Self {
        Self::on_catalog(&CatalogDb::within(db))
    }

    /// Records that `beat.node_id` runs now, and forgets workers long gone.
    pub async fn beat(&self, beat: &IpfsHeartbeat) -> Result<(), AppError> {
        sqlx::query(
            "INSERT INTO ipfs_worker_heartbeats (node_id, mode, endpoint, seen_at)
             VALUES ($1, $2, $3, now())
             ON CONFLICT (node_id) DO UPDATE
                 SET mode = EXCLUDED.mode, endpoint = EXCLUDED.endpoint, seen_at = now()",
        )
        .bind(&beat.node_id)
        .bind(beat.mode.as_str())
        .bind(&beat.endpoint)
        .execute(&self.pool)
        .await
        .map_err(db_err)?;
        sqlx::query(
            "DELETE FROM ipfs_worker_heartbeats
             WHERE seen_at < now() - make_interval(secs => $1)",
        )
        .bind(FORGET_AFTER.as_secs_f64())
        .execute(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(())
    }

    /// Removes `node_id`'s row (a worker stopping cleanly), so a replacement is not counted
    /// twice during a restart.
    pub async fn forget(&self, node_id: &str) -> Result<(), AppError> {
        sqlx::query("DELETE FROM ipfs_worker_heartbeats WHERE node_id = $1")
            .bind(node_id)
            .execute(&self.pool)
            .await
            .map_err(db_err)?;
        Ok(())
    }

    /// The workers seen within `window`, by node ID.
    pub async fn seen_within(&self, window: Duration) -> Result<Vec<IpfsHeartbeat>, AppError> {
        let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT node_id, mode, endpoint FROM ipfs_worker_heartbeats
             WHERE seen_at > now() - make_interval(secs => $1)
             ORDER BY node_id",
        )
        .bind(window.as_secs_f64())
        .fetch_all(&self.pool)
        .await
        .map_err(db_err)?;
        rows.into_iter()
            .map(|(node_id, mode, endpoint)| {
                let mode = IpfsMode::parse(&mode)
                    .ok_or_else(|| AppError::internal("unknown ipfs_worker_heartbeats.mode"))?;
                Ok(IpfsHeartbeat {
                    node_id,
                    mode,
                    endpoint,
                })
            })
            .collect()
    }
}

/// Why this node's IPFS topology is not ready, if it is not: in `sidecar` mode, more than
/// one worker with IPFS enabled among `seen` and this node (`own`, when it is a worker).
pub fn topology_problem(
    mode: IpfsMode,
    own: Option<&str>,
    seen: &[IpfsHeartbeat],
) -> Option<String> {
    if mode != IpfsMode::Sidecar {
        return None;
    }
    let mut workers: BTreeSet<&str> = seen
        .iter()
        .filter(|beat| beat.mode != IpfsMode::Off)
        .map(|beat| beat.node_id.as_str())
        .collect();
    workers.extend(own);
    (workers.len() > 1).then(|| {
        format!(
            "ipfs.mode is \"sidecar\" but {} workers ran within the last {} s: a Kubo sidecar \
             holds one node's pins, so several workers need IPFS Cluster (set ipfs.mode = \
             \"cluster\" and ipfs.cluster_url)",
            workers.len(),
            SEEN_WINDOW.as_secs()
        )
    })
}

/// The `ipfs` readiness probe: fails while [`topology_problem`] finds one, once it has
/// lasted the probe's grace.
#[derive(Debug, Clone)]
pub struct IpfsTopologyProbe {
    heartbeats: PgIpfsHeartbeats,
    mode: IpfsMode,
    own: Option<String>,
    grace: Duration,
    /// When the checks first found the current problem.
    since: Arc<Mutex<Option<Instant>>>,
}

impl IpfsTopologyProbe {
    /// `own` is this node's heartbeat ID when it runs the worker role.
    pub fn new(heartbeats: PgIpfsHeartbeats, mode: IpfsMode, own: Option<String>) -> Self {
        Self {
            heartbeats,
            mode,
            own,
            grace: Duration::ZERO,
            since: Arc::default(),
        }
    }

    /// Fails [`HealthProbe::check`] only once a problem was found for `grace` (none by
    /// default). [`Self::problem`] answers at once.
    #[must_use]
    pub fn with_grace(mut self, grace: Duration) -> Self {
        self.grace = grace;
        self
    }

    /// Whether a problem found now has lasted the grace; `false` clears the record.
    fn lasted(&self, found: bool) -> bool {
        let mut since = self.since.lock().unwrap_or_else(PoisonError::into_inner);
        if !found {
            *since = None;
            return false;
        }
        since.get_or_insert_with(Instant::now).elapsed() >= self.grace
    }

    /// The problem, if any; `Err` when the heartbeats cannot be read.
    pub async fn problem(&self) -> Result<Option<String>, AppError> {
        if self.mode != IpfsMode::Sidecar {
            return Ok(None);
        }
        let seen = self.heartbeats.seen_within(SEEN_WINDOW).await?;
        Ok(topology_problem(self.mode, self.own.as_deref(), &seen))
    }
}

#[async_trait]
impl HealthProbe for IpfsTopologyProbe {
    fn name(&self) -> &'static str {
        "ipfs"
    }

    async fn check(&self) -> Result<(), ProbeError> {
        match self.problem().await {
            Ok(Some(problem)) if self.lasted(true) => Err(ProbeError(problem)),
            Ok(Some(_)) => Ok(()),
            Ok(None) => {
                self.lasted(false);
                Ok(())
            }
            Err(err) => Err(ProbeError(format!("ipfs heartbeats: {}", err.detail()))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn beat(node: &str, mode: IpfsMode) -> IpfsHeartbeat {
        IpfsHeartbeat {
            node_id: node.into(),
            mode,
            endpoint: None,
        }
    }

    #[test]
    fn one_sidecar_worker_is_fine_and_two_need_the_cluster() {
        let one = [beat("w1", IpfsMode::Sidecar)];
        assert_eq!(topology_problem(IpfsMode::Sidecar, Some("w1"), &one), None);
        assert_eq!(topology_problem(IpfsMode::Sidecar, None, &one), None);
        let problem = topology_problem(IpfsMode::Sidecar, Some("w2"), &one).unwrap();
        assert!(problem.contains("IPFS Cluster"), "{problem}");
        let two = [beat("w1", IpfsMode::Sidecar), beat("w2", IpfsMode::Sidecar)];
        assert!(topology_problem(IpfsMode::Sidecar, None, &two).is_some());
    }

    #[test]
    fn cluster_and_off_modes_have_no_topology_problem() {
        let two = [beat("w1", IpfsMode::Cluster), beat("w2", IpfsMode::Cluster)];
        assert_eq!(topology_problem(IpfsMode::Cluster, Some("w1"), &two), None);
        assert_eq!(topology_problem(IpfsMode::Off, Some("w3"), &two), None);
        // Workers with IPFS off do not count.
        let off = [beat("w9", IpfsMode::Off)];
        assert_eq!(topology_problem(IpfsMode::Sidecar, Some("w1"), &off), None);
    }
}
