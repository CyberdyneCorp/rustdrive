//! View models of the operator area: what the Operator screens show, mapped from the API's
//! operator DTOs in `http.rs`, so an API change stays there. They mirror the answers of decision
//! K12 and carry IDs, counts, sizes, states, steps, timestamps and Rustdrive's own reasons only,
//! never tenant content (K14).
//!
//! Every answer keeps its `generated_at`, so a screen that keeps an answer after a failed
//! refresh can say how old it is (K18), and every fan-out answer its `shards_failed`, so a
//! shard that did not answer is shown as unavailable, never as zero.

use std::time::Duration;

use time::OffsetDateTime;
use uuid::Uuid;

/// A shard a fan-out could not reach, and why (an error code, never connection details). Its
/// figures are missing from every total of the answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardFailed {
    pub shard: String,
    pub reason: String,
}

/// `GET /v1/operator/overview` (K12): the install at a glance. Home's Install tile and the
/// Operator → Overview screen show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overview {
    pub generated_at: OffsetDateTime,
    pub shards: ShardCounts,
    pub tenants: TenantCounts,
    pub moves: MoveCounts,
    pub jobs: JobCounts,
    pub audit: AuditCounts,
    /// Stored bytes across the shards that answered.
    pub usage: Usage,
    /// The node that answered: behind a load balancer, any of them.
    pub node: NodeFigures,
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

/// Unfinished moves, and how many are at each step.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MoveCounts {
    pub unfinished: u64,
    /// `(step, moves)`, in the API's order.
    pub by_step: Vec<(String, u64)>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JobCounts {
    pub queued: u64,
    pub running: u64,
    pub dead: u64,
    /// How long the oldest due job has waited.
    pub oldest_due: Option<Duration>,
}

/// Tenants by the state of their audit chain's periodic verification.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AuditCounts {
    pub failed: u64,
    pub never_verified: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub bytes: u64,
    pub blobs: u64,
    /// The sum of the tenants' quotas; `None` when no tenant has one.
    pub quota_bytes: Option<u64>,
}

/// Figures of the node that answered, since it started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeFigures {
    pub version: String,
    pub roles: Vec<String>,
    pub started_at: OffsetDateTime,
    pub upload_bytes: u64,
    pub download_bytes: u64,
}

/// `GET /v1/operator/shards`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardList {
    pub generated_at: OffsetDateTime,
    pub shards: Vec<Shard>,
}

/// One registered shard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shard {
    pub id: String,
    /// `active`, `draining` or `retired`.
    pub state: String,
    pub accepts_tenants: bool,
    pub weight: u32,
    pub tenants: u64,
    /// The answering node's readiness probe; `None` when the node does not serve the shard.
    pub ready: Option<bool>,
    /// Why the probe failed, as an error code.
    pub reason: Option<String>,
}

/// The tenant placement states, in the order the state filter cycles through them.
pub const TENANT_STATES: [&str; 3] = ["provisioning", "active", "moving"];

/// `GET /v1/operator/tenants`: which page of which tenants.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TenantQuery {
    /// Only the tenants on this shard.
    pub shard: Option<String>,
    /// Only the tenants in this state ([`TENANT_STATES`]).
    pub state: Option<String>,
    pub page_size: u16,
    pub page_token: Option<String>,
}

/// One page of tenants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantPage {
    pub generated_at: OffsetDateTime,
    pub tenants: Vec<Tenant>,
    pub next_page_token: Option<String>,
    pub shards_failed: Vec<ShardFailed>,
}

/// One tenant's placement and size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tenant {
    pub tenant_id: Uuid,
    pub org_id: String,
    pub shard: String,
    pub epoch: i64,
    pub state: String,
    /// `None` when the tenant's shard did not answer.
    pub bytes: Option<u64>,
    pub blobs: Option<u64>,
    pub quota_bytes: Option<u64>,
    pub routing_keys: RoutingKeys,
}

/// How many live routing keys of each kind a tenant holds: counts, never a key.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RoutingKeys {
    pub share_link: u64,
    pub file_request: u64,
    pub access_key: u64,
    pub site_slug: u64,
}

/// `GET /v1/operator/tenants/{orgId}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantDetail {
    pub generated_at: OffsetDateTime,
    pub tenant_id: Uuid,
    pub org_id: String,
    /// The tenant's object-key prefix (`t/<shortId>/`).
    pub short_id: String,
    pub shard: String,
    pub epoch: i64,
    pub state: String,
    /// `None` when the tenant's shard did not answer.
    pub bytes: Option<u64>,
    pub blobs: Option<u64>,
    pub quota_bytes: Option<u64>,
    /// `None` when the tenant's shard did not answer.
    pub audit: Option<AuditState>,
    /// Newest first, at most 20.
    pub moves: Vec<Move>,
    pub shards_failed: Vec<ShardFailed>,
}

/// A tenant's audit chain and its last periodic verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditState {
    pub head_seq: Option<u64>,
    pub verified_seq: u64,
    pub verified_at: Option<OffsetDateTime>,
    /// `ok`, `failed`, or `None` when never verified.
    pub status: Option<String>,
    pub failed_seq: Option<u64>,
}

/// Which moves `GET /v1/operator/moves` lists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum MoveFilter {
    #[default]
    All,
    Unfinished,
    Finished,
}

impl MoveFilter {
    /// The API's `state` parameter.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Unfinished => "unfinished",
            Self::Finished => "finished",
        }
    }

    /// The next filter, wrapping around.
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Self::All => Self::Unfinished,
            Self::Unfinished => Self::Finished,
            Self::Finished => Self::All,
        }
    }
}

/// `GET /v1/operator/moves`: which page of which moves.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MoveQuery {
    pub filter: MoveFilter,
    pub page_size: u16,
    pub page_token: Option<String>,
}

/// One page of moves, newest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovePage {
    pub generated_at: OffsetDateTime,
    pub moves: Vec<Move>,
    pub next_page_token: Option<String>,
}

/// The terminal state outside every step sequence.
pub const ABORTED: &str = "aborted";

/// One tenant move, with its mode's step sequence as the server sends it (from the domain's
/// `MoveStep::sequence`), so no screen hard-codes the phase lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Move {
    pub id: Uuid,
    pub tenant_id: Uuid,
    /// `None` when the catalog no longer places the tenant.
    pub org_id: Option<String>,
    pub from: String,
    pub to: String,
    /// `fenced` or `online`.
    pub mode: String,
    pub verify_mode: String,
    pub step: String,
    /// The mode's steps in order; [`ABORTED`] is outside it.
    pub steps: Vec<String>,
    /// `step`'s index in `steps`; `None` once aborted.
    pub step_index: Option<usize>,
    pub started_at: OffsetDateTime,
    pub step_started_at: OffsetDateTime,
    pub finished_at: Option<OffsetDateTime>,
    pub fence_attempts: u32,
    pub estimate_seconds: Option<u64>,
    pub abort_requested: bool,
    pub error: Option<String>,
}

/// `GET /v1/operator/moves/{moveId}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveDetail {
    pub generated_at: OffsetDateTime,
    pub tenant_move: Move,
    pub fenced_at: Option<OffsetDateTime>,
    pub force: bool,
    /// Whether a node holds the move's lease (never which node).
    pub lease_held: bool,
    /// Who started the move (`cli:<user>`).
    pub started_by: String,
    pub verification: Option<Verification>,
    /// Online moves only.
    pub sync_restarts: Option<u32>,
    /// Online moves only: chunks verification pass 1 has compared.
    pub pass1_chunks: Option<u64>,
}

/// What the verifying step found, as counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Verification {
    pub tables_checked: u64,
    pub tables_differing: u64,
}

/// `GET /v1/operator/usage`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageReport {
    pub generated_at: OffsetDateTime,
    /// The shards that answered.
    pub shards: Vec<ShardUsage>,
    /// The largest tenants by bytes, across the shards that answered.
    pub top: Vec<TopTenant>,
    pub shards_failed: Vec<ShardFailed>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardUsage {
    pub shard: String,
    pub bytes: u64,
    pub blobs: u64,
    pub tenants: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopTenant {
    pub tenant_id: Uuid,
    pub org_id: String,
    pub shard: String,
    pub bytes: u64,
    pub blobs: u64,
    pub quota_bytes: Option<u64>,
}

/// `GET /v1/operator/jobs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobBacklog {
    pub generated_at: OffsetDateTime,
    /// One row per shard and job kind, for the shards that answered.
    pub rows: Vec<ShardJobs>,
    pub shards_failed: Vec<ShardFailed>,
}

/// One shard's backlog of one job kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardJobs {
    pub shard: String,
    pub kind: String,
    pub queued: u64,
    pub running: u64,
    pub dead: u64,
    pub oldest_due: Option<Duration>,
}
