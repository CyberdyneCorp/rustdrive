//! What the operator use cases answer (tui-console K12), shaped like the `/v1/operator/*`
//! DTOs. Every field is an identifier, a count, a size, an epoch, a state, a step, a timestamp
//! or a reason Rustdrive generated (K14): there is no field for tenant content, so a use case
//! cannot hand any over.

use std::collections::BTreeMap;

use rustdrive_domain::shard::{
    MoveMode, MoveStep, PlacementEpoch, PlacementState, ShardId, ShardState, VerifyMode,
};
use rustdrive_domain::{OrgId, TenantId, Timestamp};

use crate::ports::operator_catalog::RouteCounts;
use crate::ports::page::PageCursor;
use crate::ports::tenant_moves::MoveId;
pub use crate::tenancy::reports::QuotaFigures;

/// A shard that did not answer a fan-out, with a bounded reason without connection details.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardFailed {
    pub shard: ShardId,
    pub reason: String,
}

/// Registered shards by state, and the served ones by readiness.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShardCounts {
    pub active: u64,
    pub draining: u64,
    pub retired: u64,
    pub ready: u64,
    pub unready: u64,
}

/// Placements by state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TenantCounts {
    pub provisioning: u64,
    pub active: u64,
    pub moving: u64,
}

/// Unfinished moves, in total and by step.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MoveCounts {
    pub unfinished: u64,
    pub by_step: BTreeMap<MoveStep, u64>,
}

/// The job backlog summed over the shards that answered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JobTotals {
    pub queued: u64,
    pub running: u64,
    pub dead: u64,
    /// The longest wait of a due queued job on any shard.
    pub oldest_due_seconds: Option<u64>,
}

/// Audit verification states counted over the shards that answered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AuditTotals {
    pub failed: u64,
    pub never_verified: u64,
}

/// Storage summed over the shards that answered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsageTotals {
    pub bytes: u64,
    pub blobs: u64,
    /// The sum of the quotas that are set.
    pub quota_bytes: u64,
}

/// The answering node: these figures describe that node only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeFigures {
    pub version: String,
    pub roles: Vec<String>,
    pub started_at: Timestamp,
    /// Plaintext bytes this node received and sent since it started.
    pub upload_bytes: u64,
    pub download_bytes: u64,
}

/// `GET /v1/operator/overview`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overview {
    pub generated_at: Timestamp,
    pub shards: ShardCounts,
    pub tenants: TenantCounts,
    pub moves: MoveCounts,
    pub jobs: JobTotals,
    pub audit: AuditTotals,
    pub usage: UsageTotals,
    pub node: NodeFigures,
    pub shards_failed: Vec<ShardFailed>,
}

/// One registered shard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardRow {
    pub id: ShardId,
    pub state: ShardState,
    pub accepts_tenants: bool,
    pub weight: u32,
    pub tenants: u64,
    /// The answering node's probe; `None` when the node does not serve the shard.
    pub ready: Option<bool>,
    /// Why the probe failed: a code, never connection details.
    pub reason: Option<String>,
}

/// `GET /v1/operator/shards`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardList {
    pub generated_at: Timestamp,
    pub shards: Vec<ShardRow>,
}

/// A tenant's storage as its shard reports it: the physical bytes and blobs, the effective
/// limit, and the logical usage, plan and level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantSize {
    pub bytes: u64,
    pub blobs: u64,
    /// The effective limit (override, else the plan's); `None`: unlimited.
    pub quota_bytes: Option<u64>,
    pub quota: QuotaFigures,
}

/// One tenant of a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantRow {
    pub tenant: TenantId,
    pub org: OrgId,
    pub shard: ShardId,
    pub epoch: PlacementEpoch,
    pub state: PlacementState,
    /// `None` when the tenant's shard did not answer (it is then in `shards_failed`).
    pub size: Option<TenantSize>,
    pub routes: RouteCounts,
}

/// `GET /v1/operator/tenants`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantPage {
    pub generated_at: Timestamp,
    pub tenants: Vec<TenantRow>,
    pub next: Option<PageCursor>,
    pub shards_failed: Vec<ShardFailed>,
}

/// A tenant's audit chain and its last periodic verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditSummary {
    pub head_seq: Option<u64>,
    pub verified_seq: u64,
    pub verified_at: Option<Timestamp>,
    /// `ok`, `failed`, or `None` when never verified.
    pub status: Option<String>,
    pub failed_seq: Option<u64>,
}

/// One move, with its mode's step sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveView {
    pub id: MoveId,
    pub tenant: TenantId,
    pub org: Option<OrgId>,
    pub from: ShardId,
    pub to: ShardId,
    pub mode: MoveMode,
    pub verify_mode: VerifyMode,
    pub step: MoveStep,
    pub steps: &'static [MoveStep],
    /// The step's index in `steps`; `None` once aborted.
    pub step_index: Option<usize>,
    pub started_at: Timestamp,
    pub step_started_at: Timestamp,
    pub finished_at: Option<Timestamp>,
    pub fence_attempts: u32,
    pub estimate_seconds: Option<u64>,
    pub abort_requested: bool,
    /// Bounded.
    pub error: Option<String>,
}

/// `GET /v1/operator/tenants/{orgId}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantDetail {
    pub generated_at: Timestamp,
    pub tenant: TenantId,
    pub org: OrgId,
    pub short_id: String,
    pub shard: ShardId,
    pub epoch: PlacementEpoch,
    pub state: PlacementState,
    pub size: Option<TenantSize>,
    pub audit: Option<AuditSummary>,
    /// Newest first, at most 20.
    pub moves: Vec<MoveView>,
    pub shards_failed: Vec<ShardFailed>,
}

/// `GET /v1/operator/moves`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovePage {
    pub generated_at: Timestamp,
    pub moves: Vec<MoveView>,
    pub next: Option<PageCursor>,
}

/// What the verifying step found, reduced to counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerificationSummary {
    pub tables_checked: u64,
    pub tables_differing: u64,
}

/// `GET /v1/operator/moves/{moveId}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveDetail {
    pub generated_at: Timestamp,
    pub view: MoveView,
    pub fenced_at: Option<Timestamp>,
    pub force: bool,
    /// Whether a node holds the move's lease (never which node).
    pub lease_held: bool,
    pub started_by: String,
    pub verification: Option<VerificationSummary>,
    /// Online moves only.
    pub sync_restarts: Option<u32>,
    pub pass1_chunks: Option<u64>,
}

/// One shard's storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardUsage {
    pub shard: ShardId,
    pub bytes: u64,
    pub blobs: u64,
    pub tenants: u64,
}

/// One of the largest tenants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopTenant {
    pub tenant: TenantId,
    pub org: OrgId,
    pub shard: ShardId,
    pub bytes: u64,
    pub blobs: u64,
    /// The effective limit; `None`: unlimited.
    pub quota_bytes: Option<u64>,
    pub quota: QuotaFigures,
}

/// `GET /v1/operator/usage`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageReport {
    pub generated_at: Timestamp,
    pub shards: Vec<ShardUsage>,
    pub top: Vec<TopTenant>,
    pub shards_failed: Vec<ShardFailed>,
}

/// One shard's backlog of one job kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardJobs {
    pub shard: ShardId,
    pub kind: String,
    pub queued: u64,
    pub running: u64,
    pub dead: u64,
    pub oldest_due_seconds: Option<u64>,
}

/// `GET /v1/operator/jobs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobsReport {
    pub generated_at: Timestamp,
    pub rows: Vec<ShardJobs>,
    pub shards_failed: Vec<ShardFailed>,
}

/// One tenant's snapshot of one UTC day, with the shard that answered (quotas Q17).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotView {
    pub tenant: TenantId,
    pub org: OrgId,
    pub shard: ShardId,
    pub day: time::Date,
    pub logical_bytes: u64,
    pub peak_bytes: u64,
    pub reserved_bytes: u64,
    pub physical_bytes: u64,
    pub versions: u64,
    pub plan: Option<rustdrive_domain::PlanName>,
    pub limit_bytes: Option<u64>,
    pub taken_at: Timestamp,
}

/// `GET /v1/operator/usage/snapshots`: the days of one page of tenants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotPage {
    pub generated_at: Timestamp,
    /// By organization, then day.
    pub rows: Vec<SnapshotView>,
    pub next: Option<PageCursor>,
    pub shards_failed: Vec<ShardFailed>,
}
