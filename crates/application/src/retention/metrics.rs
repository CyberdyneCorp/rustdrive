//! The retention metrics (`deploy/observability/metrics.yaml`, retention task 3.5).
//!
//! The gauges describe one shard as one worker sees it ([`super::AutomaticDeletion`] sets them
//! when it checks the clocks and when the worker is scraped), so every worker reports its own
//! clock and dashboards take the maximum. No label names a tenant or a hold (R6).

use metrics::{counter, describe_counter, describe_gauge, gauge};
use rustdrive_domain::shard::ShardId;

pub const REFUSALS: &str = "rustdrive_retention_refusals_total";
pub const PRUNED: &str = "rustdrive_versions_pruned_total";
pub const ACTIVE_HOLDS: &str = "rustdrive_legal_holds_active";
pub const PAUSED: &str = "rustdrive_retention_paused";
pub const CLOCK_SKEW: &str = "rustdrive_retention_clock_skew_seconds";

/// Where a deletion of preserved content was refused: the `path` label of [`REFUSALS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusedPath {
    /// A permanent delete of a node.
    NodeDelete,
    /// Emptying the trash, which kept some items.
    TrashEmpty,
    /// The delete of a version.
    VersionDelete,
    /// The undo of a node whose relationship failed.
    NodeUndo,
    /// Shredding one blob.
    BlobShred,
    /// Shredding the tenant's keys.
    TenantShred,
    /// A hold that landed after the trash purge listed the item.
    TrashPurge,
    /// A hold that landed after version pruning listed the file.
    VersionPrune,
}

impl RefusedPath {
    pub const ALL: [RefusedPath; 8] = [
        RefusedPath::NodeDelete,
        RefusedPath::TrashEmpty,
        RefusedPath::VersionDelete,
        RefusedPath::NodeUndo,
        RefusedPath::BlobShred,
        RefusedPath::TenantShred,
        RefusedPath::TrashPurge,
        RefusedPath::VersionPrune,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            RefusedPath::NodeDelete => "node.delete",
            RefusedPath::TrashEmpty => "trash.empty",
            RefusedPath::VersionDelete => "version.delete",
            RefusedPath::NodeUndo => "creation.undo",
            RefusedPath::BlobShred => "keys.shred_blob",
            RefusedPath::TenantShred => "keys.shred_tenant",
            RefusedPath::TrashPurge => "trash.purge",
            RefusedPath::VersionPrune => "versions.prune",
        }
    }
}

/// Counts one refused deletion.
pub fn record_refusal(path: RefusedPath) {
    counter!(REFUSALS, "path" => path.as_str()).increment(1);
}

/// Counts versions `versions.prune` deleted.
pub(crate) fn record_pruned(versions: usize) {
    counter!(PRUNED).increment(versions as u64);
}

pub(crate) fn set_paused(shard: &ShardId, paused: bool) {
    gauge!(PAUSED, "shard" => shard.to_string()).set(if paused { 1.0 } else { 0.0 });
}

pub(crate) fn set_clock_skew(shard: &ShardId, seconds: f64) {
    gauge!(CLOCK_SKEW, "shard" => shard.to_string()).set(seconds);
}

#[allow(clippy::cast_precision_loss, reason = "a hold count")]
pub(crate) fn set_active_holds(shard: &ShardId, holds: u64) {
    gauge!(ACTIVE_HOLDS, "shard" => shard.to_string()).set(holds as f64);
}

/// Describes the counter a process that answers requests records.
pub fn describe_refusals() {
    describe_counter!(
        REFUSALS,
        "Deletions refused because the content is preserved, by path"
    );
}

/// Describes the worker's metrics and records the counters at zero.
pub fn register_worker_metrics() {
    describe_refusals();
    describe_counter!(PRUNED, "Versions deleted by version pruning");
    describe_gauge!(ACTIVE_HOLDS, "Legal holds not lifted, by shard");
    describe_gauge!(
        PAUSED,
        "1 while retention.paused stops automatic deletion on this worker, 0 otherwise"
    );
    describe_gauge!(
        CLOCK_SKEW,
        metrics::Unit::Seconds,
        "How far the database's clock is from this worker's, or behind where it was"
    );
    counter!(PRUNED).absolute(0);
    for path in RefusedPath::ALL {
        counter!(REFUSALS, "path" => path.as_str()).absolute(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The contract lists exactly these metrics, with the labels recorded here.
    #[test]
    fn the_contract_lists_the_retention_metrics() {
        let text = include_str!("../../../../deploy/observability/metrics.yaml");
        let entries: Vec<&str> = text
            .split("\n  - name: ")
            .skip(1)
            .filter(|entry| entry.lines().any(|l| l.trim() == "owner: retention"))
            .collect();
        let mut listed: Vec<&str> = entries
            .iter()
            .map(|e| e.lines().next().unwrap().trim())
            .collect();
        let mut ours = vec![REFUSALS, PRUNED, ACTIVE_HOLDS, PAUSED, CLOCK_SKEW];
        listed.sort_unstable();
        ours.sort_unstable();
        assert_eq!(listed, ours);
        let paths = RefusedPath::ALL.map(RefusedPath::as_str).join(", ");
        let refusals = entries.iter().find(|e| e.starts_with(REFUSALS)).unwrap();
        assert!(refusals.contains(&format!("path: [{paths}]")), "{refusals}");
    }
}
