//! Admin endpoints: audit log, keys and jobs (`/v1/admin/...`).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

/// One entry of the tenant's hash-chained audit log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AuditEntry {
    pub seq: i64,
    /// Hex SHA-256 of the previous entry (zeros for the first).
    pub prev_hash: String,
    /// Hex `SHA-256(prev_hash ‖ canonical_json(entry))`.
    pub entry_hash: String,
    pub actor: Option<String>,
    /// `restricted` for an entry the caller may read nothing of but its place in the chain:
    /// those about legal holds need `drive.admin.legal_hold`.
    pub action: String,
    pub target: Option<String>,
    #[schema(value_type = Object)]
    pub payload: Map<String, Value>,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AuditPage {
    pub entries: Vec<AuditEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

/// `GET /v1/admin/audit` and `GET /v1/admin/audit/export`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct AuditQuery {
    /// First sequence to return.
    pub from: Option<i64>,
    pub page_size: Option<u16>,
    pub page_token: Option<String>,
}

/// `POST /v1/admin/audit/verify`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct VerifyAuditRequest {
    /// Start at this sequence instead of the beginning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<i64>,
    /// Check the checkpoint anchors on Arweave too (phase 6). Default: on when the tenant has
    /// anchoring enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchors: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct VerifyAuditReport {
    pub ok: bool,
    pub entries_checked: u64,
    pub checkpoints_checked: u64,
    /// Last sequence verified.
    pub checked_through: Option<i64>,
    /// First sequence whose hash or checkpoint signature fails.
    pub first_failed_seq: Option<i64>,
    pub reason: Option<String>,
    /// The anchor step (phase 6), when it ran. `ok` is `false` when it failed; `unchecked`
    /// leaves `ok` to the chain alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchors: Option<crate::anchoring::AnchorCheck>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RotationState {
    Running,
    Completed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct KeyRotation {
    pub id: Uuid,
    pub from_version: u32,
    pub to_version: u32,
    pub state: RotationState,
    /// DEKs re-wrapped so far.
    pub rewrapped: u64,
    #[serde(with = "time::serde::rfc3339")]
    pub started_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub finished_at: Option<OffsetDateTime>,
}

/// `GET /v1/admin/keys`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct KeyStatus {
    pub active_kek_version: u32,
    /// Cipher for new blobs: `xchacha20poly1305` or `aes256gcm`.
    pub cipher: String,
    /// The running or most recent rotation.
    pub rotation: Option<KeyRotation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ShredTarget {
    /// The blob behind `versionId` (every version sharing that blob).
    Blob,
    /// The tenant's KEK: all of the tenant's content.
    Tenant,
}

/// `POST /v1/admin/keys/shred`. Irreversible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ShredRequest {
    pub target: ShredTarget,
    /// Required for `blob`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_id: Option<Uuid>,
    /// Required for `tenant`: the caller's tenant ID, typed out as confirmation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_tenant_id: Option<Uuid>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Running,
    Succeeded,
    /// Failed every attempt; requeue it after fixing the cause.
    Dead,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub id: Uuid,
    pub kind: String,
    pub state: JobState,
    pub attempts: u32,
    pub max_attempts: u32,
    #[serde(with = "time::serde::rfc3339")]
    pub run_at: OffsetDateTime,
    pub last_error: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct JobList {
    pub jobs: Vec<Job>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

/// `GET /v1/admin/jobs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct ListJobsQuery {
    /// Default `dead`.
    pub state: Option<JobState>,
    pub kind: Option<String>,
    pub page_size: Option<u16>,
    pub page_token: Option<String>,
}
