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

use crate::usage::PlanStatus;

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
    /// The effective storage limit (operator override, else the plan's); `null`: unlimited.
    pub quota_bytes: Option<u64>,
    /// Every stored version at its uploaded size, trash included (the tenant's figure);
    /// `bytes` is the physical, deduplicated one. `null` when the shard did not answer.
    #[serde(default)]
    pub logical_bytes: Option<u64>,
    /// The effective limit again, under its quotas name.
    #[serde(default)]
    pub limit_bytes: Option<u64>,
    #[serde(default)]
    pub plan: Option<String>,
    #[serde(default)]
    pub plan_status: Option<PlanStatus>,
    /// `0`, a warning level or `100`.
    #[serde(default)]
    pub level: Option<u8>,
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
    /// The effective storage limit (operator override, else the plan's); `null`: unlimited.
    pub quota_bytes: Option<u64>,
    /// Every stored version at its uploaded size, trash included (the tenant's figure);
    /// `bytes` is the physical, deduplicated one. `null` when the shard did not answer.
    #[serde(default)]
    pub logical_bytes: Option<u64>,
    /// The effective limit again, under its quotas name.
    #[serde(default)]
    pub limit_bytes: Option<u64>,
    #[serde(default)]
    pub plan: Option<String>,
    #[serde(default)]
    pub plan_status: Option<PlanStatus>,
    /// `0`, a warning level or `100`.
    #[serde(default)]
    pub level: Option<u8>,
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
    /// The effective storage limit; `null`: unlimited.
    pub quota_bytes: Option<u64>,
    /// Every stored version at its uploaded size; `bytes` is the physical figure.
    #[serde(default)]
    pub logical_bytes: u64,
    /// The effective limit again, under its quotas name.
    #[serde(default)]
    pub limit_bytes: Option<u64>,
    #[serde(default)]
    pub plan: Option<String>,
    #[serde(default)]
    pub plan_status: Option<PlanStatus>,
    #[serde(default)]
    pub level: u8,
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

/// One tenant's figures of one UTC day, with the physical bytes (quotas Q17).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OperatorUsageSnapshot {
    pub org_id: String,
    pub tenant_id: Uuid,
    /// The shard that answered.
    pub shard: String,
    /// `YYYY-MM-DD`.
    #[schema(example = "2026-12-14")]
    pub day: String,
    /// Logical bytes at the end of the day.
    pub used_bytes: u64,
    /// The day's highest logical bytes.
    pub peak_bytes: u64,
    pub pending_bytes: u64,
    /// Live blobs' bytes after deduplication: the operator's cost.
    pub physical_bytes: u64,
    pub versions: u64,
    pub plan: Option<String>,
    pub limit_bytes: Option<u64>,
    #[serde(with = "time::serde::rfc3339")]
    pub taken_at: OffsetDateTime,
}

/// `GET /v1/operator/usage/snapshots`: the days of one page of tenants, by organization then
/// day.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OperatorUsageSnapshotPage {
    #[serde(with = "time::serde::rfc3339")]
    pub generated_at: OffsetDateTime,
    pub snapshots: Vec<OperatorUsageSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
    pub shards_failed: Vec<ShardFailed>,
}

/// `GET /v1/operator/usage/snapshots`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct OperatorSnapshotsQuery {
    /// One organization; absent: every tenant, a page of tenants at a time.
    pub org: Option<String>,
    /// First day, `YYYY-MM-DD`; default 30 days before `to`.
    pub from: Option<String>,
    /// Last day, `YYYY-MM-DD`; default yesterday (UTC). At most 400 days after `from`.
    pub to: Option<String>,
    /// Tenants per page: 1–100, default 20. Each page holds every day of its tenants.
    pub page_size: Option<u16>,
    pub page_token: Option<String>,
}

#[cfg(test)]
mod tests {
    use serde::de::DeserializeOwned;
    use serde_json::{Value, json};

    use super::*;

    fn at() -> OffsetDateTime {
        OffsetDateTime::UNIX_EPOCH
    }

    fn failed() -> Vec<ShardFailed> {
        vec![ShardFailed {
            shard: "s1".into(),
            reason: "timeout".into(),
        }]
    }

    /// An online move in `catching_up`.
    fn a_move() -> OperatorMove {
        OperatorMove {
            id: Uuid::from_u128(7),
            tenant_id: Uuid::from_u128(1),
            org_id: Some("acme".into()),
            from: "s0".into(),
            to: "s1".into(),
            mode: "online".into(),
            verify_mode: "incremental".into(),
            step: "catching_up".into(),
            steps: vec!["planned".into(), "syncing".into(), "catching_up".into()],
            step_index: Some(2),
            started_at: at(),
            step_started_at: at(),
            finished_at: None,
            fence_attempts: 0,
            estimate_seconds: Some(30),
            abort_requested: false,
            error: None,
        }
    }

    /// The JSON of `value`, after checking it reads back unchanged.
    fn round_trip<T>(value: &T) -> Value
    where
        T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
    {
        let json = serde_json::to_value(value).unwrap();
        let back: T = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(&back, value);
        json
    }

    /// Every field name in `json` is camelCase. `byStep` is a map keyed by step names.
    fn assert_camel_case(json: &Value) {
        match json {
            Value::Object(fields) => {
                for (name, value) in fields {
                    assert!(!name.contains('_'), "{name} is not camelCase");
                    if name != "byStep" {
                        assert_camel_case(value);
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(assert_camel_case),
            _ => {}
        }
    }

    fn check<T>(value: &T) -> Value
    where
        T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
    {
        let json = round_trip(value);
        assert_camel_case(&json);
        json
    }

    #[test]
    fn the_overview_round_trips_in_camel_case() {
        let overview = OperatorOverview {
            generated_at: at(),
            shards: ShardCounts::default(),
            tenants: TenantCounts::default(),
            moves: MoveCounts {
                unfinished: 1,
                by_step: BTreeMap::from([("catching_up".to_owned(), 1)]),
            },
            jobs: JobTotals {
                oldest_due_seconds: Some(4),
                ..JobTotals::default()
            },
            audit: AuditTotals::default(),
            usage: UsageTotals::default(),
            node: NodeFigures {
                version: "1.0.0".into(),
                roles: vec!["api".into()],
                started_at: at(),
                upload_bytes: 1,
                download_bytes: 2,
            },
            shards_failed: failed(),
        };
        let json = check(&overview);
        assert_eq!(json["moves"]["byStep"], json!({"catching_up": 1}));
        assert_eq!(json["jobs"]["oldestDueSeconds"], 4);
        assert_eq!(
            json["shardsFailed"][0],
            json!({"shard": "s1", "reason": "timeout"})
        );
        assert_eq!(json["node"]["startedAt"], "1970-01-01T00:00:00Z");
    }

    #[test]
    fn shards_and_tenants_round_trip_in_camel_case() {
        let shards = OperatorShardList {
            generated_at: at(),
            shards: vec![OperatorShard {
                id: "s0".into(),
                state: "active".into(),
                accepts_tenants: true,
                weight: 1,
                tenants: 3,
                ready: Some(false),
                reason: Some("probe_timeout".into()),
            }],
        };
        assert_eq!(check(&shards)["shards"][0]["acceptsTenants"], true);
        let tenant = OperatorTenant {
            tenant_id: Uuid::from_u128(1),
            org_id: "acme".into(),
            shard: "s0".into(),
            epoch: 2,
            state: "active".into(),
            bytes: None,
            blobs: None,
            quota_bytes: None,
            logical_bytes: None,
            limit_bytes: None,
            plan: None,
            plan_status: None,
            level: None,
            routing_keys: RoutingKeyCounts {
                share_link: 1,
                ..RoutingKeyCounts::default()
            },
        };
        let page = OperatorTenantPage {
            generated_at: at(),
            tenants: vec![tenant],
            next_page_token: Some("t".into()),
            shards_failed: failed(),
        };
        let json = check(&page);
        assert_eq!(json["nextPageToken"], "t");
        assert_eq!(json["tenants"][0]["routingKeys"]["shareLink"], 1);
        assert_eq!(json["tenants"][0]["bytes"], Value::Null, "unknown, not 0");
        let detail = OperatorTenantDetail {
            generated_at: at(),
            tenant_id: Uuid::from_u128(1),
            org_id: "acme".into(),
            short_id: "000000000001".into(),
            shard: "s0".into(),
            epoch: 2,
            state: "moving".into(),
            bytes: Some(10),
            blobs: Some(1),
            quota_bytes: Some(100),
            logical_bytes: Some(40),
            limit_bytes: Some(100),
            plan: Some("pro".into()),
            plan_status: Some(PlanStatus::Operator),
            level: Some(0),
            audit: Some(OperatorAuditState {
                head_seq: Some(9),
                verified_seq: 8,
                verified_at: Some(at()),
                status: Some("failed".into()),
                failed_seq: Some(9),
            }),
            moves: vec![a_move()],
            shards_failed: Vec::new(),
        };
        let json = check(&detail);
        assert_eq!(json["audit"]["failedSeq"], 9);
        assert_eq!(json["moves"][0]["stepIndex"], 2);
        assert_eq!(json["logicalBytes"], 40);
        assert_eq!(json["planStatus"], "operator");
    }

    #[test]
    fn usage_snapshots_round_trip_with_physical_bytes() {
        let page = OperatorUsageSnapshotPage {
            generated_at: at(),
            snapshots: vec![OperatorUsageSnapshot {
                org_id: "acme".into(),
                tenant_id: Uuid::from_u128(1),
                shard: "s0".into(),
                day: "2026-12-14".into(),
                used_bytes: 70,
                peak_bytes: 80,
                pending_bytes: 5,
                physical_bytes: 50,
                versions: 3,
                plan: Some("pro".into()),
                limit_bytes: Some(100),
                taken_at: at(),
            }],
            next_page_token: None,
            shards_failed: failed(),
        };
        let json = check(&page);
        assert_eq!(json["snapshots"][0]["physicalBytes"], 50);
        assert_eq!(json["snapshots"][0]["day"], "2026-12-14");
        assert!(json.get("nextPageToken").is_none());
    }

    #[test]
    fn moves_round_trip_with_their_steps_and_index() {
        let page = OperatorMovePage {
            generated_at: at(),
            moves: vec![a_move()],
            next_page_token: None,
        };
        let json = check(&page);
        assert!(
            json.get("nextPageToken").is_none(),
            "omitted on the last page"
        );
        let m = &json["moves"][0];
        assert_eq!(m["steps"], json!(["planned", "syncing", "catching_up"]));
        assert_eq!(
            (m["step"].clone(), m["stepIndex"].clone()),
            (json!("catching_up"), json!(2))
        );
        assert_eq!(m["verifyMode"], "incremental");
        assert_eq!(m["finishedAt"], Value::Null);
    }

    #[test]
    fn a_move_detail_nests_the_move_and_carries_counts_only() {
        let detail = OperatorMoveDetail {
            generated_at: at(),
            tenant_move: a_move(),
            fenced_at: None,
            force: false,
            lease_held: true,
            started_by: "cli:ops".into(),
            verification: Some(VerificationSummary {
                tables_checked: 54,
                tables_differing: 1,
            }),
            sync_restarts: Some(2),
            pass1_chunks: Some(17),
        };
        let json = check(&detail);
        assert_eq!(json["move"]["id"], Uuid::from_u128(7).to_string());
        assert_eq!(
            json["verification"],
            json!({"tablesChecked": 54, "tablesDiffering": 1})
        );
        assert_eq!(
            (json["syncRestarts"].clone(), json["pass1Chunks"].clone()),
            (json!(2), json!(17))
        );
        assert_eq!(json["leaseHeld"], true);
        let names: Vec<&str> = json
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            names,
            [
                "fencedAt",
                "force",
                "generatedAt",
                "leaseHeld",
                "move",
                "pass1Chunks",
                "startedBy",
                "syncRestarts",
                "verification",
            ],
            "no replication or verification record"
        );
    }

    #[test]
    fn usage_and_jobs_round_trip_in_camel_case() {
        let usage = OperatorUsage {
            generated_at: at(),
            shards: vec![ShardUsage {
                shard: "s0".into(),
                bytes: 10,
                blobs: 1,
                tenants: 1,
            }],
            top: vec![TopTenant {
                tenant_id: Uuid::from_u128(1),
                org_id: "acme".into(),
                shard: "s0".into(),
                bytes: 10,
                blobs: 1,
                quota_bytes: Some(100),
                logical_bytes: 30,
                limit_bytes: Some(100),
                plan: Some("pro".into()),
                plan_status: Some(PlanStatus::Entitled),
                level: 0,
            }],
            shards_failed: failed(),
        };
        let json = check(&usage);
        assert_eq!(json["top"][0]["quotaBytes"], 100);
        assert_eq!(json["top"][0]["logicalBytes"], 30);
        assert_eq!(json["top"][0]["planStatus"], "entitled");
        let jobs = OperatorJobs {
            generated_at: at(),
            rows: vec![ShardJobs {
                shard: "s0".into(),
                kind: "thumbnail".into(),
                queued: 1,
                running: 0,
                dead: 2,
                oldest_due_seconds: None,
            }],
            shards_failed: Vec::new(),
        };
        assert_eq!(check(&jobs)["rows"][0]["oldestDueSeconds"], Value::Null);
    }

    #[test]
    fn queries_read_camel_case_parameters() {
        let q: OperatorTenantsQuery =
            serde_json::from_value(json!({"shard": "s0", "pageSize": 5, "pageToken": "t"}))
                .unwrap();
        assert_eq!((q.page_size, q.page_token.as_deref()), (Some(5), Some("t")));
        let q: OperatorMovesQuery =
            serde_json::from_value(json!({"state": "all", "pageSize": 2})).unwrap();
        assert_eq!((q.state.as_deref(), q.page_size), (Some("all"), Some(2)));
        let q: OperatorUsageQuery = serde_json::from_value(json!({"top": 3})).unwrap();
        assert_eq!(q.top, Some(3));
    }
}
