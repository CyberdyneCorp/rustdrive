//! View models of the operator area: what the Operator screens show, mapped from the API's
//! operator DTOs in `http.rs`, so an API change stays there. They carry IDs, counts, sizes,
//! states and timestamps only, never tenant content (K14).

use std::time::Duration;

/// `GET /v1/operator/overview` (K12): the install at a glance. Home's Install tile shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overview {
    pub shards: ShardCounts,
    pub tenants: TenantCounts,
    /// Moves not finished yet.
    pub unfinished_moves: u64,
    pub jobs: JobCounts,
    pub usage: Usage,
    /// The version of the node that answered (behind a load balancer, any of them).
    pub node_version: String,
    /// Shards the fan-out could not reach: their figures are missing from the totals.
    pub shards_failed: Vec<ShardFailed>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShardCounts {
    pub active: u64,
    pub draining: u64,
    pub retired: u64,
    pub ready: u64,
    pub unready: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TenantCounts {
    pub provisioning: u64,
    pub active: u64,
    pub moving: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JobCounts {
    pub queued: u64,
    pub running: u64,
    pub dead: u64,
    /// How long the oldest due job has waited.
    pub oldest_due: Option<Duration>,
}

/// Stored bytes across the shards that answered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub bytes: u64,
    pub blobs: u64,
    /// The sum of the tenants' quotas; `None` when no tenant has one.
    pub quota_bytes: Option<u64>,
}

/// A shard a fan-out could not reach, and why (an error code, never connection details).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardFailed {
    pub shard: String,
    pub reason: String,
}
