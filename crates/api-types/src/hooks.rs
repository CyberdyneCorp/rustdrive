//! Upload hooks (`/v1/hooks`, `/v1/hook-bindings`, phase 5, decisions C15 and C19): tenant
//! WebAssembly components implementing `rustdrive:hooks/upload-hook@0.1.0`, bound to the
//! pre-commit or post-commit trigger. Every route needs `rustdrive:admin` and
//! `drive.admin.hooks`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

/// `POST /v1/hooks`, with the component (`application/wasm`) as the body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct UploadHookQuery {
    /// A lowercase letter, then lowercase letters, digits or `_`: the component writes
    /// metadata in `hook.<name>`. Each upload under a name is its next version.
    #[param(example = "exif_extractor")]
    pub name: String,
}

/// A stored component version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct HookComponent {
    pub id: Uuid,
    pub name: String,
    /// 1 for the first upload under the name.
    pub version: u32,
    /// Hex SHA-256 of the component bytes.
    pub sha256: String,
    /// The WIT package version it implements, e.g. `0.1.0`.
    pub wit_version: String,
    pub size: u64,
    /// `staged` until a binding uses it, then `bound`.
    pub state: HookComponentState,
    pub created_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HookComponentState {
    Staged,
    Bound,
}

/// `GET /v1/hooks`: by name, then version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct HookComponentList {
    pub components: Vec<HookComponent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

/// `POST /v1/hooks/{id}/test`, with the sample file as the body (at most
/// `upload.simple_max_bytes`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct TestHookQuery {
    /// The sample's file name, as the hook sees it.
    pub name: String,
    /// The sample's MIME type; absent: `application/octet-stream`.
    pub mime_type: Option<String>,
}

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HookOutcome {
    Accepted,
    Rejected,
    Completed,
    /// The component returned an error.
    Failed,
    Trapped,
    Timeout,
    /// Fuel or memory ran out.
    LimitExceeded,
    /// The hooks role lost the run.
    Crashed,
}

/// An annotation a hook adds on the run's version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct HookAnnotation {
    #[schema(value_type = Object)]
    pub anchor: Value,
    #[schema(value_type = Object)]
    pub body: Value,
}

/// One line a component logged (its own `log` calls and its stdout and stderr).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct HookLogLine {
    /// 0 trace, 1 debug, 2 info, 3 warn, 4 error.
    pub level: u8,
    pub message: String,
}

/// What one run decided and would write.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct HookRunResult {
    pub outcome: HookOutcome,
    /// A rejection's reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The document for `hook.<name>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<Object>)]
    pub metadata: Option<Map<String, Value>>,
    pub labels: Vec<String>,
    pub annotations: Vec<HookAnnotation>,
    pub logs: Vec<HookLogLine>,
    pub fuel: u64,
    pub duration_ms: u64,
    /// What failed, for a failed, trapped or crashed run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `POST /v1/hooks/{id}/test`: the pre-commit run, then the post-commit run when the first
/// accepted. Nothing is committed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct HookTestResult {
    pub pre_commit: HookRunResult,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_commit: Option<HookRunResult>,
}

/// `pre_commit`, `post_commit`, or `test` for a run of the test endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HookTrigger {
    PreCommit,
    PostCommit,
    Test,
}

/// One recorded run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct HookRun {
    pub id: Uuid,
    /// Absent for a test run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding_id: Option<Uuid>,
    pub trigger: HookTrigger,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_id: Option<Uuid>,
    pub outcome: HookOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub fuel: u64,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

/// `GET /v1/hooks/{id}/runs`, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct HookRunList {
    pub runs: Vec<HookRun>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

/// Which uploads a binding runs for; absent fields do not restrict.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct HookBindingFilter {
    /// Only uploads into this folder's subtree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<Uuid>,
    /// Only these MIME types (at most 50).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mime_types: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_size: Option<u64>,
}

/// The triggers a binding can use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HookBindingTrigger {
    PreCommit,
    PostCommit,
}

/// `POST /v1/hook-bindings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateHookBindingRequest {
    pub component_id: Uuid,
    pub trigger: HookBindingTrigger,
    #[serde(default)]
    pub filter: HookBindingFilter,
    /// Lower runs first; ties by binding ID.
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub enabled: bool,
    /// A failed run accepts the upload instead of rejecting it (pre-commit only).
    #[serde(default)]
    pub fail_open: bool,
}

/// `PATCH /v1/hook-bindings/{id}`: only the fields present change. A `componentId` must be
/// another version of the same component name (rebinding, the rollback path).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpdateHookBindingRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<HookBindingFilter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fail_open: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct HookBinding {
    pub id: Uuid,
    pub component_id: Uuid,
    pub trigger: HookBindingTrigger,
    pub filter: HookBindingFilter,
    pub priority: i32,
    pub enabled: bool,
    pub fail_open: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// `GET /v1/hook-bindings`: by trigger, priority, then ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct HookBindingList {
    pub bindings: Vec<HookBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}
