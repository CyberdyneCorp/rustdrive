//! The read-only operator API (`/v1/operator/*`, tui-console K12).
//!
//! Every field is an identifier, a count, a size, an epoch, a state, a step, a timestamp or a
//! reason Rustdrive generated (K14). A test over the OpenAPI document holds these schemas to
//! that allowlist of field names: adding a field means adding it there, on purpose.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

/// A shard that did not answer a fan-out within the time allowed. Its figures are left out of
/// every total, never counted as zero.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ShardFailed {
    pub shard: String,
    /// Why, at most 300 characters, without connection details.
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ShardCounts {
    pub active: u64,
    pub draining: u64,
    pub retired: u64,
    /// Served shards whose probe on the answering node passed.
    pub ready: u64,
    pub unready: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TenantCounts {
    pub provisioning: u64,
    pub active: u64,
    pub moving: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MoveCounts {
    pub unfinished: u64,
    /// Unfinished moves by step.
    pub by_step: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct JobTotals {
    pub queued: u64,
    pub running: u64,
    pub dead: u64,
    /// The longest wait of a due queued job on any shard that answered.
    pub oldest_due_seconds: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AuditTotals {
    /// Tenants whose last periodic verification failed.
    pub failed: u64,
    pub never_verified: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UsageTotals {
    pub bytes: u64,
    pub blobs: u64,
    /// The sum of the quotas that are set.
    pub quota_bytes: u64,
}

/// The node that answered. Behind a load balancer each answer may come from another node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NodeFigures {
    pub version: String,
    pub roles: Vec<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub started_at: OffsetDateTime,
    /// Plaintext bytes this node received since it started.
    pub upload_bytes: u64,
    /// Plaintext bytes this node sent since it started.
    pub download_bytes: u64,
}

/// `GET /v1/operator/overview`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OperatorOverview {
    #[serde(with = "time::serde::rfc3339")]
    pub generated_at: OffsetDateTime,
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OperatorShard {
    pub id: String,
    /// `active`, `draining` or `retired`.
    pub state: String,
    pub accepts_tenants: bool,
    pub weight: u32,
    pub tenants: u64,
    /// The answering node's probe; `null` when the node does not serve the shard.
    pub ready: Option<bool>,
    /// Why the probe failed: `probe_failed` or `probe_timeout`.
    pub reason: Option<String>,
}

/// `GET /v1/operator/shards`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OperatorShardList {
    #[serde(with = "time::serde::rfc3339")]
    pub generated_at: OffsetDateTime,
    pub shards: Vec<OperatorShard>,
}

/// How many live routing keys of each kind a tenant holds. Counts only, never a key.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RoutingKeyCounts {
    pub share_link: u64,
    pub file_request: u64,
    pub access_key: u64,
    pub site_slug: u64,
}

/// One tenant of a page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OperatorTenant {
    pub tenant_id: Uuid,
    pub org_id: String,
    pub shard: String,
    pub epoch: i64,
    /// `provisioning`, `active` or `moving`.
    pub state: String,
    /// `null` when the tenant's shard did not answer (it is in `shardsFailed`).
    pub bytes: Option<u64>,
    pub blobs: Option<u64>,
    pub quota_bytes: Option<u64>,
    pub routing_keys: RoutingKeyCounts,
}

/// `GET /v1/operator/tenants`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OperatorTenantPage {
    #[serde(with = "time::serde::rfc3339")]
    pub generated_at: OffsetDateTime,
    pub tenants: Vec<OperatorTenant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
    pub shards_failed: Vec<ShardFailed>,
}

/// `GET /v1/operator/tenants`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct OperatorTenantsQuery {
    /// Only tenants placed on this shard.
    pub shard: Option<String>,
    /// Only tenants in this placement state: `provisioning`, `active` or `moving`.
    pub state: Option<String>,
    /// 1–500, default 100.
    pub page_size: Option<u16>,
    pub page_token: Option<String>,
}

/// A tenant's audit chain and its last periodic verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OperatorAuditState {
    pub head_seq: Option<u64>,
    pub verified_seq: u64,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub verified_at: Option<OffsetDateTime>,
    /// `ok`, `failed`, or `null` when never verified.
    pub status: Option<String>,
    pub failed_seq: Option<u64>,
}

/// One tenant move with its mode's step sequence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OperatorMove {
    pub id: Uuid,
    pub tenant_id: Uuid,
    /// `null` when the catalog no longer places the tenant.
    pub org_id: Option<String>,
    pub from: String,
    pub to: String,
    /// `fenced` or `online`.
    pub mode: String,
    pub verify_mode: String,
    pub step: String,
    /// The mode's steps in order; `aborted` is outside it.
    pub steps: Vec<String>,
    /// `step`'s index in `steps`; `null` once aborted.
    pub step_index: Option<u32>,
    #[serde(with = "time::serde::rfc3339")]
    pub started_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub step_started_at: OffsetDateTime,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub finished_at: Option<OffsetDateTime>,
    pub fence_attempts: u32,
    pub estimate_seconds: Option<u64>,
    pub abort_requested: bool,
    /// At most 300 characters.
    pub error: Option<String>,
}

/// `GET /v1/operator/tenants/{orgId}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OperatorTenantDetail {
    #[serde(with = "time::serde::rfc3339")]
    pub generated_at: OffsetDateTime,
    pub tenant_id: Uuid,
    pub org_id: String,
    /// The tenant's object-key prefix (`t/<shortId>/`).
    pub short_id: String,
    pub shard: String,
    pub epoch: i64,
    pub state: String,
    pub bytes: Option<u64>,
    pub blobs: Option<u64>,
    pub quota_bytes: Option<u64>,
    /// `null` when the tenant's shard did not answer.
    pub audit: Option<OperatorAuditState>,
    /// Newest first, at most 20.
    pub moves: Vec<OperatorMove>,
    pub shards_failed: Vec<ShardFailed>,
}

/// `GET /v1/operator/moves`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OperatorMovePage {
    #[serde(with = "time::serde::rfc3339")]
    pub generated_at: OffsetDateTime,
    pub moves: Vec<OperatorMove>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

/// `GET /v1/operator/moves`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct OperatorMovesQuery {
    /// `unfinished` (default), `finished` or `all`.
    pub state: Option<String>,
    /// 1–500, default 100.
    pub page_size: Option<u16>,
    pub page_token: Option<String>,
}

/// What the verifying step found, as counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct VerificationSummary {
    pub tables_checked: u64,
    pub tables_differing: u64,
}

/// `GET /v1/operator/moves/{moveId}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OperatorMoveDetail {
    #[serde(with = "time::serde::rfc3339")]
    pub generated_at: OffsetDateTime,
    #[serde(rename = "move")]
    pub tenant_move: OperatorMove,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub fenced_at: Option<OffsetDateTime>,
    pub force: bool,
    /// Whether a node holds the move's lease (never which node).
    pub lease_held: bool,
    /// Who started the move (`cli:<user>`).
    pub started_by: String,
    pub verification: Option<VerificationSummary>,
    /// Online moves only.
    pub sync_restarts: Option<u32>,
    /// Online moves only: chunks verification pass 1 has compared.
    pub pass1_chunks: Option<u64>,
}

/// One shard's storage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ShardUsage {
    pub shard: String,
    pub bytes: u64,
    pub blobs: u64,
    pub tenants: u64,
}

/// One of the largest tenants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TopTenant {
    pub tenant_id: Uuid,
    pub org_id: String,
    pub shard: String,
    pub bytes: u64,
    pub blobs: u64,
    pub quota_bytes: Option<u64>,
}

/// `GET /v1/operator/usage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OperatorUsage {
    #[serde(with = "time::serde::rfc3339")]
    pub generated_at: OffsetDateTime,
    pub shards: Vec<ShardUsage>,
    pub top: Vec<TopTenant>,
    pub shards_failed: Vec<ShardFailed>,
}

/// `GET /v1/operator/usage`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct OperatorUsageQuery {
    /// How many of the largest tenants to list: 1–100, default 20.
    pub top: Option<u16>,
}

/// One shard's backlog of one job kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ShardJobs {
    pub shard: String,
    pub kind: String,
    pub queued: u64,
    pub running: u64,
    pub dead: u64,
    pub oldest_due_seconds: Option<u64>,
}

/// `GET /v1/operator/jobs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OperatorJobs {
    #[serde(with = "time::serde::rfc3339")]
    pub generated_at: OffsetDateTime,
    pub rows: Vec<ShardJobs>,
    pub shards_failed: Vec<ShardFailed>,
}
