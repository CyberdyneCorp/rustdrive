//! View models of the tenant-admin area: what the Admin screens show, mapped from the API's
//! types in `http.rs`, so an API change stays there. Admin data lives only in memory (K9).
//!
//! Enumerations the screens act on (a job's state, a rotation's state, a webhook's status) are
//! enums; the rest are the server's words, shown as they come.

mod retention;

use std::path::PathBuf;
use std::time::Duration;

use time::OffsetDateTime;
use uuid::Uuid;

pub use self::retention::{
    Applied, Due, Effective, HeldTarget, Hold, HoldChange, HoldOn, HoldTarget, Lifted, NewHold,
    Policy, PolicyChange, PolicyOutcome, PolicyPreview, PolicyScope, Rules, Source, TrashPeriod,
    Waiting,
};

/// One page of a listing and the token of the next, if there is one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page<T> {
    pub rows: Vec<T>,
    pub next: Option<String>,
}

impl<T> Page<T> {
    /// A page with nothing after it.
    pub fn last(rows: Vec<T>) -> Self {
        Self { rows, next: None }
    }
}

// Jobs.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum JobState {
    Queued,
    Running,
    Succeeded,
    /// Failed every attempt; it can be requeued.
    Dead,
}

impl JobState {
    pub const ALL: [Self; 4] = [Self::Queued, Self::Running, Self::Dead, Self::Succeeded];

    pub fn name(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Dead => "dead",
        }
    }
}

/// The filters of `GET /v1/admin/jobs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct JobQuery {
    pub state: Option<JobState>,
    pub kind: Option<String>,
    pub page: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub id: Uuid,
    pub kind: String,
    pub state: JobState,
    pub attempts: u32,
    pub max_attempts: u32,
    pub run_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
    pub last_error: Option<String>,
}

/// Home's Jobs tile (K5): dead jobs (`GET /v1/admin/jobs?state=dead`) and the queued backlog.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobsHealth {
    /// Dead jobs on the first page.
    pub dead: u64,
    /// More dead jobs exist than one page holds ("100+").
    pub dead_more: bool,
    /// Queued jobs on the first page.
    pub queued: u64,
    /// More queued jobs exist than one page holds ("100+").
    pub queued_more: bool,
    /// How long the oldest queued job of the first page has been due. The server lists jobs by
    /// ID, so past one page this is a lower bound.
    pub oldest_queued: Option<Duration>,
}

// Keys.

/// Home's Keys tile: `GET /v1/admin/keys`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeysHealth {
    pub active_version: u32,
    pub cipher: String,
    /// The running or most recent rotation.
    pub rotation: Option<Rotation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RotationState {
    Running,
    Completed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rotation {
    pub from_version: u32,
    pub to_version: u32,
    pub state: RotationState,
    /// DEKs re-wrapped so far; the server reports no total.
    pub rewrapped: u64,
    pub started_at: OffsetDateTime,
    pub finished_at: Option<OffsetDateTime>,
}

/// `GET /v1/admin/keys`, with the caller's tenant (from `GET /v1/me`), which a tenant shred
/// asks the user to type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyStatus {
    pub tenant: Uuid,
    pub cipher: String,
    pub active_version: u32,
    pub rotation: Option<Rotation>,
}

/// What a shred destroys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Shred {
    /// The tenant's KEK; the typed tenant ID is sent as `confirmTenantId`.
    Tenant { confirm: Uuid },
    /// The blob behind a version.
    Blob { version: Uuid },
}

// Groups.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub id: Uuid,
    pub name: String,
    pub members: u32,
    pub created_by: String,
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub subject: String,
    pub added_by: String,
    pub added_at: OffsetDateTime,
}

// Audit.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEntry {
    pub seq: i64,
    pub at: OffsetDateTime,
    pub actor: Option<String>,
    pub action: String,
    pub target: Option<String>,
}

/// The outcome of `POST /v1/admin/audit/verify`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Verdict {
    pub ok: bool,
    pub entries_checked: u64,
    pub checkpoints_checked: u64,
    pub checked_through: Option<i64>,
    pub first_failed_seq: Option<i64>,
    pub reason: Option<String>,
    /// The anchor step, when it ran: `ok`, `failed` or `unchecked`, and its detail.
    pub anchors: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Anchor {
    pub checkpoint_seq: i64,
    /// `pending`, `submitted`, `confirmed`, `failed` or `skipped_no_credits`.
    pub state: String,
    /// The Arweave transaction (the bundle's, else the item's), for a link.
    pub transaction: Option<String>,
    pub submitted_at: Option<OffsetDateTime>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Anchoring {
    pub enabled: bool,
    pub interval_minutes: u32,
    pub anchors: Vec<Anchor>,
}

/// Where an export went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exported {
    pub path: PathBuf,
    pub bytes: u64,
    pub lines: u64,
}

// Egress.

/// `None`: every public host; an empty list: none.
pub type Egress = Option<Vec<String>>;

// Webhooks.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Webhook {
    pub id: Uuid,
    pub owner: String,
    pub target_url: String,
    /// The event kinds it is filtered to; empty: every kind.
    pub kinds: Vec<String>,
    pub active: bool,
    /// `owner` or `delivery_failures`, when disabled.
    pub disabled_reason: Option<String>,
    pub failing_since: Option<OffsetDateTime>,
}

/// A webhook to create, or the fields to change.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WebhookForm {
    pub target_url: String,
    pub kinds: Vec<String>,
    /// Edits only: turn it on or off.
    pub active: Option<bool>,
}

/// A created webhook and its signing secret, which the server shows this once. `Debug` leaves
/// the secret out.
#[derive(Clone, PartialEq, Eq)]
pub struct CreatedWebhook {
    pub webhook: Webhook,
    pub secret: String,
}

impl std::fmt::Debug for CreatedWebhook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatedWebhook")
            .field("webhook", &self.webhook)
            .field("secret", &REDACTED)
            .finish()
    }
}

/// What `Debug` shows for a secret.
const REDACTED: &str = "<redacted>";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery {
    pub at: OffsetDateTime,
    pub kind: String,
    /// `succeeded`, `failed`, `skipped_unauthorized` or `blocked_egress`.
    pub status: String,
    pub attempt: u32,
    pub response_code: Option<u16>,
    pub error: Option<String>,
    /// Where a replay from this delivery starts.
    pub cursor: Option<String>,
}

// Hooks.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookComponent {
    pub id: Uuid,
    pub name: String,
    pub version: u32,
    pub size: u64,
    /// `staged` or `bound`.
    pub state: String,
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookRun {
    pub at: OffsetDateTime,
    /// `pre_commit`, `post_commit` or `test`.
    pub trigger: String,
    pub outcome: String,
    pub reason: Option<String>,
    pub duration_ms: u64,
    pub fuel: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookBinding {
    pub id: Uuid,
    pub component: Uuid,
    pub trigger: String,
    pub priority: i32,
    pub enabled: bool,
    pub fail_open: bool,
}

/// A change to one binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BindingChange {
    Enabled(bool),
    FailOpen(bool),
}

/// A test run's sample.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HookSample {
    pub name: String,
    pub mime_type: String,
    pub body: String,
}

/// One phase of a test run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestPhase {
    pub outcome: String,
    pub reason: Option<String>,
    pub labels: Vec<String>,
    pub logs: Vec<String>,
    pub duration_ms: u64,
    pub fuel: u64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookTest {
    pub pre_commit: TestPhase,
    pub post_commit: Option<TestPhase>,
}

// Credits.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerEntry {
    pub at: OffsetDateTime,
    /// `grant`, `reserve`, `settle` or `refund`.
    pub kind: String,
    /// Winston, signed as the server gives it.
    pub amount: String,
    pub reference: Option<String>,
    pub actor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credits {
    /// Winston.
    pub balance: String,
    pub ledger: Page<LedgerEntry>,
}

// IPFS remote pinning.

/// The settings; the token is never read back, only whether one is stored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pinning {
    pub endpoint: Option<String>,
    pub enabled: bool,
    pub token_set: bool,
    pub updated_by: Option<String>,
}

/// New settings; `token: None` keeps the stored one. `Debug` leaves the token out.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct PinningForm {
    pub endpoint: String,
    pub token: Option<String>,
    pub enabled: bool,
}

impl std::fmt::Debug for PinningForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PinningForm")
            .field("endpoint", &self.endpoint)
            .field("token", &self.token.as_ref().map(|_| REDACTED))
            .field("enabled", &self.enabled)
            .finish()
    }
}

// Bucket aliases.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BucketAlias {
    pub name: String,
    pub folder: Uuid,
    pub created_by: String,
    pub created_at: OffsetDateTime,
}

// Access keys.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyKind {
    S3,
    Webdav,
}

impl KeyKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::S3 => "s3",
            Self::Webdav => "webdav",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessKey {
    pub id: String,
    pub kind: KeyKind,
    pub label: String,
    pub read_only: bool,
    pub created_at: OffsetDateTime,
    pub last_used_at: Option<OffsetDateTime>,
    pub expires_at: Option<OffsetDateTime>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NewAccessKey {
    pub kind: KeyKind,
    pub label: String,
    pub read_only: bool,
}

/// A created key and its secret, which the server shows this once. `Debug` leaves the secret
/// out.
#[derive(Clone, PartialEq, Eq)]
pub struct CreatedKey {
    pub key: AccessKey,
    pub secret: String,
}

impl std::fmt::Debug for CreatedKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatedKey")
            .field("key", &self.key)
            .field("secret", &REDACTED)
            .finish()
    }
}

// Sites.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    pub folder: Uuid,
    pub slug: String,
    /// `rustdrive`, `ipfs` or `arweave`.
    pub target: String,
    /// `building`, `published`, `failed` or `unpublished`.
    pub state: String,
    pub url: String,
    pub published_at: OffsetDateTime,
}

// Storage usage (`drive.admin.quotas`).

/// `GET /v1/admin/usage`: the organization's figures with the plan's state. The plan and the
/// override are read-only here: operators set them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageOverview {
    pub usage: crate::remote::StorageUsage,
    /// `entitled`, `operator`, `fallback`, `unknown_plan` or `unauthorized`.
    pub plan_status: String,
    pub expires_at: Option<OffsetDateTime>,
    /// The last successful plan sync; `None`: never.
    pub synced_at: Option<OffsetDateTime>,
    pub sync_error: Option<String>,
    pub override_bytes: Option<u64>,
    pub override_reason: Option<String>,
    /// `None`: never reconciled, and nothing is refused until then.
    pub reconciled_at: Option<OffsetDateTime>,
}

/// One user's figures and cap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserUsage {
    pub subject: String,
    pub used: u64,
    pub pending: u64,
    /// `None`: no cap.
    pub cap: Option<u64>,
    pub level: u8,
}
