//! `GET /v1/operator/shards` and `rustdrive admin shard list`: the shard registry with tenant
//! counts and the answering node's readiness of each shard (K12, S10).

use std::collections::BTreeMap;
use std::sync::Arc;

use rustdrive_domain::shard::ShardId;

use super::types::{ShardList, ShardRow};
use super::{OperatorContext, OperatorServices, undetermined};
use crate::error::AppError;
use crate::ports::health::HealthProbe;

/// A shard's readiness on this node: `(ready, reason)`; `ready` is `None` when the node does
/// not probe the shard, and the reason is a code, never the probe's message.
pub(super) type Readiness = (Option<bool>, Option<String>);

/// Every registered shard: state, intake, weight, placements and readiness.
pub async fn shards(s: &OperatorServices, _op: &OperatorContext) -> Result<ShardList, AppError> {
    s.cache.get_or_load("shards".to_owned(), load(s)).await
}

async fn load(s: &OperatorServices) -> Result<ShardList, AppError> {
    let (registered, counts) = futures::try_join!(s.directory.shards(), s.catalog.tenant_counts())
        .map_err(undetermined)?;
    let mut ready = probe_all(s).await;
    let shards = registered
        .into_iter()
        .map(|shard| {
            let (ready, reason) = ready.remove(&shard.id).unwrap_or((None, None));
            ShardRow {
                tenants: counts.get(&shard.id).copied().unwrap_or(0),
                id: shard.id,
                state: shard.state,
                accepts_tenants: shard.accepts_tenants,
                weight: shard.weight,
                ready,
                reason,
            }
        })
        .collect();
    Ok(ShardList {
        generated_at: s.clock.now(),
        shards,
    })
}

/// Runs the probe of every served shard that has one, at once, each within `probe_timeout`.
pub(super) async fn probe_all(s: &OperatorServices) -> BTreeMap<ShardId, Readiness> {
    let probes = s.shards.iter().filter_map(|shard| {
        let probe = shard.probe.clone()?;
        Some(async move { (shard.id.clone(), probe_one(probe, s).await) })
    });
    futures::future::join_all(probes)
        .await
        .into_iter()
        .collect()
}

async fn probe_one(probe: Arc<dyn HealthProbe>, s: &OperatorServices) -> Readiness {
    match tokio::time::timeout(s.probe_timeout, probe.check()).await {
        Ok(Ok(())) => (Some(true), None),
        Ok(Err(_)) => (Some(false), Some("probe_failed".to_owned())),
        Err(_) => (Some(false), Some("probe_timeout".to_owned())),
    }
}
