//! Audit checkpoint anchoring on Arweave (`/v1/admin/audit/anchoring`, phase 6, decisions
//! C13 and C14): `rustdrive:admin`, the admin role and `drive.admin.audit`. Each change is
//! audited (`audit.anchoring_updated`).

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::ToSchema;

/// `PUT /v1/admin/audit/anchoring`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PutAnchoring {
    pub enabled: bool,
    /// Minutes between anchors, 15 to 10,080 (one week); each anchor costs an upload.
    #[schema(example = 60, minimum = 15, maximum = 10080)]
    pub interval_minutes: u32,
}

/// Where one checkpoint's anchor stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AnchorState {
    Pending,
    Submitted,
    Confirmed,
    Failed,
    /// The tenant had no credits; the next interval tries again.
    SkippedNoCredits,
}

/// The anchor of one signed checkpoint: only its head hash and signature were uploaded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AuditAnchor {
    pub checkpoint_seq: i64,
    pub state: AnchorState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_tx: Option<String>,
    /// Winston.
    pub cost: String,
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub submitted_at: Option<OffsetDateTime>,
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub confirmed_at: Option<OffsetDateTime>,
}

/// `GET /v1/admin/audit/anchoring`: the setting and one page of anchors, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Anchoring {
    pub enabled: bool,
    pub interval_minutes: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_by: Option<String>,
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub updated_at: Option<OffsetDateTime>,
    pub anchors: Vec<AuditAnchor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

/// The outcome of the anchor step of an audit verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AnchorCheckStatus {
    Ok,
    /// An anchor does not match its checkpoint, or a confirmed anchor is missing.
    Failed,
    /// The Arweave gateway could not be reached: nothing was checked, nothing passed.
    Unchecked,
}

/// The anchor step: anchors found on Arweave by tags and the installation wallet, compared
/// with the local checkpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AnchorCheck {
    pub status: AnchorCheckStatus,
    pub checked: u64,
    /// Checkpoint sequences whose anchor does not match.
    pub mismatched: Vec<i64>,
    /// Checkpoint sequences anchored locally that Arweave does not return.
    pub missing: Vec<i64>,
}
