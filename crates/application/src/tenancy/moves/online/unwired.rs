//! [`UnwiredReplicator`]: the replicator of a node without the logical-replication adapter
//! (until `PgTenantReplicator`, W2-LOGICAL, is wired; removed by the phase-9 exit gate).
//!
//! Its probe reports every prerequisite unmet, so `--mode auto` runs fenced moves and
//! `--mode online` refuses naming the adapter; no online move can start through it. Teardown
//! and listing find nothing, so an online move recorded by another node still aborts here
//! (the replication janitor of a node with the adapter drops what such a move left); every
//! other call is 501.

use async_trait::async_trait;
use rustdrive_domain::shard::ShardId;

use crate::error::AppError;
use crate::ports::tenant_moves::MoveId;
use crate::ports::tenant_replicator::{
    AppliedKey, Lsn, Prerequisite, PrerequisiteCheck, ProbeReport, ReplicatedMove,
    ReplicationObject, ReplicationProgress, ReplicationSide, ReplicationStarted, TenantReplicator,
};

/// What the probe reports for every prerequisite.
pub const NOT_IN_THIS_BUILD: &str = "the logical-replication adapter is not wired on this node";

/// See the module documentation.
#[derive(Debug, Clone, Copy, Default)]
pub struct UnwiredReplicator;

fn unwired() -> AppError {
    AppError::not_implemented("online tenant moves")
}

fn checks(shard: &ShardId, items: &[Prerequisite]) -> Vec<PrerequisiteCheck> {
    items
        .iter()
        .map(|item| PrerequisiteCheck {
            shard: shard.clone(),
            item: *item,
            found: NOT_IN_THIS_BUILD.to_owned(),
            ok: false,
        })
        .collect()
}

#[async_trait]
impl TenantReplicator for UnwiredReplicator {
    async fn probe(&self, from: &ShardId, to: &ShardId) -> Result<ProbeReport, AppError> {
        let mut all = checks(from, &Prerequisite::SOURCE);
        all.extend(checks(to, &Prerequisite::DESTINATION));
        Ok(ProbeReport {
            from: from.clone(),
            to: to.clone(),
            checks: all,
            source_wal: None,
        })
    }

    async fn start(&self, _m: &ReplicatedMove) -> Result<ReplicationStarted, AppError> {
        Err(unwired())
    }

    async fn progress(&self, _m: &ReplicatedMove) -> Result<ReplicationProgress, AppError> {
        Err(unwired())
    }

    async fn start_tracking(&self, _m: &ReplicatedMove) -> Result<(), AppError> {
        Err(unwired())
    }

    async fn emit_marker(&self, _m: &ReplicatedMove, _seq: u32) -> Result<Lsn, AppError> {
        Err(unwired())
    }

    async fn applied_through(&self, _m: &ReplicatedMove, _lsn: Lsn) -> Result<bool, AppError> {
        Err(unwired())
    }

    async fn applied_keys(&self, _m: &ReplicatedMove) -> Result<Vec<AppliedKey>, AppError> {
        Err(unwired())
    }

    async fn disable(&self, _m: &ReplicatedMove) -> Result<(), AppError> {
        Err(unwired())
    }

    async fn enable(&self, _m: &ReplicatedMove) -> Result<(), AppError> {
        Err(unwired())
    }

    async fn teardown(
        &self,
        _shard: &ShardId,
        _side: ReplicationSide,
        _id: MoveId,
    ) -> Result<(), AppError> {
        Ok(())
    }

    async fn list_objects(&self, _shard: &ShardId) -> Result<Vec<ReplicationObject>, AppError> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_probe_names_the_missing_adapter_for_every_item() {
        let (s0, s1) = (ShardId::single(), ShardId::parse("s1").unwrap());
        let report = UnwiredReplicator.probe(&s0, &s1).await.unwrap();
        assert!(!report.ready());
        assert_eq!(report.unchecked().count(), 0);
        let missing = report.describe_missing();
        assert!(
            missing.starts_with("s0: server_version (the logical"),
            "{missing}"
        );
        assert!(missing.contains("s1: create subscription"), "{missing}");
    }
}
