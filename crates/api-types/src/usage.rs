//! Storage usage and quotas (change `quotas-usage-metering`, decision Q15): `GET /v1/usage`
//! for every member, and the tenant admin's `/v1/admin/usage*` (`drive.admin.quotas` with the
//! `rustdrive:admin` scope). Bytes are logical: every stored version at its uploaded size,
//! trash included, never reduced by deduplication. Pending bytes are the declared lengths of
//! unfinished resumable uploads. Levels are percentages of the limit: `0`, a warning level
//! (`80`, `95` by default) or `100`.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};

/// Whose limit a figure or a refusal is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuotaScope {
    /// The organization's limit (its plan, or an operator override).
    Tenant,
    /// One user's cap, set by a tenant admin.
    User,
}

/// How the organization's plan was resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    /// A current organization entitlement named a configured plan.
    Entitled,
    /// An operator recorded the plan.
    Operator,
    /// No current entitlement, or never synced: the fallback plan.
    Fallback,
    /// Current entitlements named only plans the installation does not configure.
    UnknownPlan,
    /// Pyloros refused the sync's credential; the cached plan stands.
    Unauthorized,
}

/// The organization's figures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TenantUsage {
    pub used_bytes: u64,
    pub pending_bytes: u64,
    /// `null`: unlimited.
    pub limit_bytes: Option<u64>,
    /// `0`, a warning level or `100`.
    pub level: u8,
    /// `null` before the first plan sync, or when the installation configures no plan.
    pub plan: Option<String>,
}

/// The caller's own figures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CallerUsage {
    pub used_bytes: u64,
    pub pending_bytes: u64,
    /// `null`: no cap.
    pub cap_bytes: Option<u64>,
    pub level: u8,
}

/// `GET /v1/usage`: the organization's figures and the caller's, nothing about other users.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub tenant: TenantUsage,
    pub caller: CallerUsage,
    /// Whether writes past a limit are refused now: the organization has a limit or the caller
    /// a cap, and its counters have been reconciled once.
    pub enforced: bool,
}

/// `GET /v1/admin/usage`: [`Usage`] with the plan's state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AdminUsage {
    pub tenant: TenantUsage,
    pub caller: CallerUsage,
    pub enforced: bool,
    pub plan_status: PlanStatus,
    /// When the entitlement (or the operator-recorded plan) expires; `null`: never, or none.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub entitlement_expires_at: Option<OffsetDateTime>,
    /// The last successful plan sync; `null`: never.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub synced_at: Option<OffsetDateTime>,
    /// Why the last plan sync failed, when it did.
    pub sync_error: Option<String>,
    /// The operator's override, which replaces the plan's limit while set.
    pub override_bytes: Option<u64>,
    pub override_reason: Option<String>,
    /// When the counters were last recomputed from the stored versions; `null`: never, and
    /// until then nothing is refused.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub reconciled_at: Option<OffsetDateTime>,
}

/// One user's figures (`GET /v1/admin/usage/users`, `PUT .../cap`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UserUsage {
    /// The user's subject ID.
    pub subject: String,
    pub used_bytes: u64,
    pub pending_bytes: u64,
    /// `null`: no cap.
    pub cap_bytes: Option<u64>,
    pub level: u8,
}

/// `GET /v1/admin/usage/users`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UserUsagePage {
    pub users: Vec<UserUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

/// The order of `GET /v1/admin/usage/users`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UserUsageSort {
    /// Most used bytes first (the default).
    #[default]
    Used,
    /// Capped users first, largest cap first.
    Cap,
}

/// `GET /v1/admin/usage/users`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct ListUserUsageQuery {
    /// Default `used`.
    pub sort: Option<UserUsageSort>,
    /// 1–1000, default 100.
    pub page_size: Option<u16>,
    pub page_token: Option<String>,
}

/// `PUT /v1/admin/usage/users/{subject}/cap`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PutCapRequest {
    /// The cap in bytes; it may be below the user's current usage.
    pub cap_bytes: u64,
}

/// One tenant's figures of one UTC day, taken after the day ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UsageSnapshot {
    /// `YYYY-MM-DD`.
    #[schema(example = "2026-12-14")]
    pub day: String,
    /// At the end of the day.
    pub used_bytes: u64,
    /// The day's highest used bytes.
    pub peak_bytes: u64,
    pub pending_bytes: u64,
    pub versions: u64,
    pub plan: Option<String>,
    pub limit_bytes: Option<u64>,
    /// When the snapshot was taken: late when no worker ran right after midnight.
    #[serde(with = "time::serde::rfc3339")]
    pub taken_at: OffsetDateTime,
}

/// `GET /v1/admin/usage/snapshots`, oldest day first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UsageSnapshotList {
    pub snapshots: Vec<UsageSnapshot>,
}

/// `GET /v1/admin/usage/snapshots`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct SnapshotQuery {
    /// First day, `YYYY-MM-DD`; default 30 days before `to`.
    pub from: Option<String>,
    /// Last day, `YYYY-MM-DD`; default yesterday (UTC). At most 400 days after `from`.
    pub to: Option<String>,
}
