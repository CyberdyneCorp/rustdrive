//! The tenant-admin area of [`FakeRemote`]: its data lives in [`FakeAdmin`] (the fake's
//! `admin` field), and each call is recorded as `Call::Admin(AdminCall::..)` through
//! `FakeRemote::begin`, so tests can inject failures and read the request log.
//!
//! It checks what the server checks where a screen can tell: unknown IDs are `NotFound`,
//! duplicate names a 409, a mistyped tenant ID or a malformed URL or host a 400, and only dead
//! jobs can be requeued.

mod data;
pub mod retention;

use std::fmt::Write as _;
use std::path::Path;

use async_trait::async_trait;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::AdminRemote;
use super::types::{
    AccessKey, Anchoring, AuditEntry, BindingChange, BucketAlias, CreatedKey, CreatedWebhook,
    Credits, Delivery, Egress, Exported, Group, HeldTarget, Hold, HoldChange, HoldOn, HookBinding,
    HookComponent, HookRun, HookSample, HookTest, Job, JobQuery, JobState, JobsHealth, KeyStatus,
    KeysHealth, Member, NewAccessKey, NewHold, Page, Pinning, PinningForm, Policy, PolicyChange,
    PolicyOutcome, PolicyPreview, PolicyScope, Rotation, RotationState, Rules, Shred, Site,
    TestPhase, UsageOverview, UserUsage, Verdict, Webhook, WebhookForm,
};
use crate::remote::fake::level_of;
use crate::remote::fake::{Call, FakeRemote, Inner};
use crate::remote::{RemoteError, RemoteResult, UsageFigure};

/// 2026-01-01T00:00:00Z: admin data is dated from here, so frames are stable.
const EPOCH: i64 = 1_767_225_600;

/// Rows per page of the fake's listings, small enough for tests to page.
pub const PAGE: usize = 50;

/// Rows per page of the Home tiles' job counts, as `http.rs` asks of the server.
const HEALTH_PAGE: usize = 100;

/// The demo's clock: the queued backlog ages against it, so frames are stable.
fn now() -> OffsetDateTime {
    at(10 * 60)
}

/// The admin data the fake serves.
#[derive(Debug, Default)]
pub struct FakeAdmin {
    pub(crate) jobs: Vec<Job>,
    pub(crate) keys: Option<KeyStatus>,
    pub(crate) shredded: Vec<Shred>,
    pub(crate) groups: Vec<Group>,
    pub(crate) members: Vec<(Uuid, Member)>,
    pub(crate) audit: Vec<AuditEntry>,
    pub(crate) verdict: Option<Verdict>,
    pub(crate) anchoring: Option<Anchoring>,
    pub(crate) egress: Egress,
    pub(crate) webhooks: Vec<Webhook>,
    pub(crate) deliveries: Vec<(Uuid, Delivery)>,
    pub(crate) replays: Vec<(Uuid, String)>,
    pub(crate) hooks: Vec<HookComponent>,
    pub(crate) runs: Vec<(Uuid, HookRun)>,
    pub(crate) bindings: Vec<HookBinding>,
    pub(crate) balance: String,
    pub(crate) ledger: Vec<super::types::LedgerEntry>,
    pub(crate) pinning: Pinning,
    pub(crate) aliases: Vec<BucketAlias>,
    pub(crate) keys_issued: Vec<AccessKey>,
    pub(crate) sites: Vec<Site>,
    /// The plan's state; its figures are the fake's own (`FakeRemote::set_usage`).
    pub(crate) plan: UsageOverview,
    pub(crate) user_usage: Vec<UserUsage>,
    pub(crate) retention: retention::FakeRetention,
    next_id: u128,
}

impl FakeAdmin {
    fn id(&mut self) -> Uuid {
        self.next_id += 1;
        // Spread over all digits, so short IDs differ as real ones do.
        Uuid::from_u128(
            self.next_id
                .wrapping_mul(0x9E37_79B9_7F4A_7C15_F39C_C060_5CED_C835),
        )
    }
}

/// One admin call the screens made.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AdminCall {
    JobsHealth,
    KeysHealth,
    ListJobs(JobQuery),
    RequeueJob(Uuid),
    KeyStatus,
    RotateKeys,
    Shred(Shred),
    ListGroups,
    CreateGroup(String),
    DeleteGroup(Uuid),
    ListMembers(Uuid),
    AddMember(Uuid, String),
    RemoveMember(Uuid, String),
    AuditLog(Option<i64>),
    VerifyLog(Option<i64>),
    Anchoring,
    SetAnchoring(bool, u32),
    ExportAudit,
    Egress,
    SetEgress(Egress),
    ListWebhooks,
    CreateWebhook(WebhookForm),
    UpdateWebhook(Uuid),
    DeleteWebhook(Uuid),
    Deliveries(Uuid),
    ReplayWebhook(Uuid, String),
    ListHooks,
    HookRuns(Uuid),
    TestHook(Uuid),
    UploadHook(String),
    ListBindings,
    ChangeBinding(Uuid, BindingChange),
    DeleteBinding(Uuid),
    Credits,
    Pinning,
    SetPinning,
    ListAliases,
    CreateAlias(String),
    DeleteAlias(String),
    ListKeys,
    CreateKey(String),
    RevokeKey(String),
    ListSites,
    UsageOverview,
    ListUserUsage,
    SetCap(String, u64),
    ClearCap(String),
    RefreshPlan,
    ListPolicies,
    Policy(PolicyScope),
    PreviewPolicy(PolicyScope, Rules),
    /// Whether it carried a confirmation token comes last.
    PutPolicy(PolicyScope, Rules, bool),
    CancelPolicyChange(PolicyScope),
    /// Whether lifted holds were asked for too.
    ListHolds(bool),
    PlaceHold(NewHold),
    HoldTargets(Uuid),
    AddHoldTargets(Uuid, Vec<HoldOn>),
    LiftHold {
        hold: Uuid,
        name: String,
        reason: String,
    },
}

/// Fills `fake` with the demo install's admin data (`rustdrive tui --demo`).
pub(crate) fn demo(fake: &FakeRemote) {
    let mut inner = fake.lock();
    data::fill(&mut inner.admin);
    retention::fill(&mut inner.admin);
    inner.usage = Some(data::usage());
}

/// The demo tenant's key status (tests).
pub fn demo_keys() -> KeyStatus {
    data::keys()
}

/// `EPOCH` plus `minutes`.
pub(crate) fn at(minutes: i64) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(EPOCH).unwrap_or(OffsetDateTime::UNIX_EPOCH)
        + Duration::minutes(minutes)
}

impl FakeRemote {
    /// Adds a job (tests).
    pub fn add_job(&self, kind: &str, state: JobState, last_error: Option<&str>) -> Uuid {
        let mut inner = self.lock();
        let admin = &mut inner.admin;
        let id = admin.id();
        admin.jobs.push(data::job(id, kind, state, last_error));
        id
    }

    /// Makes audit verification in the Audit screen return `verdict` (by default it passes).
    pub fn set_verdict(&self, verdict: Verdict) {
        self.lock().admin.verdict = Some(verdict);
    }

    /// What the screens shredded, in order (tests).
    pub fn shredded(&self) -> Vec<Shred> {
        self.lock().admin.shredded.clone()
    }

    /// The members of `group` (tests).
    pub fn members_of(&self, group: Uuid) -> Vec<String> {
        let inner = self.lock();
        let members = inner.admin.members.iter().filter(|(g, _)| *g == group);
        members.map(|(_, m)| m.subject.clone()).collect()
    }

    /// The jobs as the fake holds them (tests).
    pub fn jobs(&self) -> Vec<Job> {
        self.lock().admin.jobs.clone()
    }

    /// The stored egress allowlist (tests).
    pub fn stored_egress(&self) -> Egress {
        self.lock().admin.egress.clone()
    }

    /// The users' figures and caps (tests).
    pub fn user_usage(&self) -> Vec<UserUsage> {
        self.lock().admin.user_usage.clone()
    }

    /// The groups (tests).
    pub fn groups(&self) -> Vec<Group> {
        self.lock().admin.groups.clone()
    }

    /// The webhooks (tests).
    pub fn webhooks(&self) -> Vec<Webhook> {
        self.lock().admin.webhooks.clone()
    }

    /// The hook bindings (tests).
    pub fn bindings(&self) -> Vec<HookBinding> {
        self.lock().admin.bindings.clone()
    }

    /// Adds `count` older failed deliveries to `webhook` (tests of paging).
    pub fn add_deliveries(&self, webhook: Uuid, count: i64) {
        let mut inner = self.lock();
        for index in 0..count {
            let delivery = Delivery {
                at: at(6 * 60 - index),
                kind: "file.updated".into(),
                status: "failed".into(),
                attempt: 1,
                response_code: Some(500),
                error: Some(format!("server error #{index}")),
                cursor: Some(format!("o{index:06}")),
            };
            inner.admin.deliveries.push((webhook, delivery));
        }
    }

    /// The replays asked for: the webhook and the cursor it starts after (tests).
    pub fn replays(&self) -> Vec<(Uuid, String)> {
        self.lock().admin.replays.clone()
    }

    fn admin(&self, call: AdminCall) -> RemoteResult<std::sync::MutexGuard<'_, Inner>> {
        self.begin(Call::Admin(call))
    }
}

/// One page of `rows` from `page` (a row offset), as the server pages.
fn page_of<T: Clone>(rows: &[T], page: Option<&str>) -> Page<T> {
    let start = page.and_then(|p| p.parse::<usize>().ok()).unwrap_or(0);
    let end = (start + PAGE).min(rows.len());
    let next = (end < rows.len()).then(|| end.to_string());
    Page {
        rows: rows.get(start..end).unwrap_or_default().to_vec(),
        next,
    }
}

fn conflict(message: &str) -> RemoteError {
    RemoteError::Rejected {
        status: 409,
        message: message.to_owned(),
    }
}

fn invalid(message: &str) -> RemoteError {
    RemoteError::Rejected {
        status: 400,
        message: message.to_owned(),
    }
}

/// The server's check of a webhook target: an absolute `https` URL.
fn check_url(url: &str) -> RemoteResult<()> {
    let rest = url.strip_prefix("https://").unwrap_or_default();
    if rest.is_empty() || rest.contains(' ') {
        return Err(invalid("targetUrl must be an absolute https URL"));
    }
    Ok(())
}

/// The server's check of an allowlist host: lowercase, a name or `*.suffix`.
fn check_host(host: &str) -> RemoteResult<()> {
    let name = host.strip_prefix("*.").unwrap_or(host);
    let valid = !name.is_empty()
        && name.contains('.')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-');
    if valid {
        Ok(())
    } else {
        Err(invalid(&format!("invalid host `{host}`")))
    }
}

/// The user whose cap changes; the server refuses a subject outside the organization (422).
fn capped_user<'a>(inner: &'a mut Inner, subject: &str) -> RemoteResult<&'a mut UserUsage> {
    let mut users = inner.admin.user_usage.iter_mut();
    users
        .find(|user| user.subject == subject)
        .ok_or_else(|| RemoteError::Rejected {
            status: 422,
            message: format!("`{subject}` is not a user of this organization"),
        })
}

#[async_trait]
impl AdminRemote for FakeRemote {
    /// Home's Jobs tile, counted from the fake's jobs as the server pages them (100 a page),
    /// aged against the demo's clock ([`now`]).
    async fn jobs_health(&self) -> RemoteResult<JobsHealth> {
        let inner = self.admin(AdminCall::JobsHealth)?;
        let jobs = &inner.admin.jobs;
        let count = |state| jobs.iter().filter(|j| j.state == state).count();
        let (dead, queued) = (count(JobState::Dead), count(JobState::Queued));
        let queued_jobs = jobs.iter().filter(|j| j.state == JobState::Queued);
        let oldest = queued_jobs.take(HEALTH_PAGE).map(|j| j.run_at).min();
        Ok(JobsHealth {
            dead: dead.min(HEALTH_PAGE) as u64,
            dead_more: dead > HEALTH_PAGE,
            queued: queued.min(HEALTH_PAGE) as u64,
            queued_more: queued > HEALTH_PAGE,
            oldest_queued: oldest.and_then(|run_at| (now() - run_at).try_into().ok()),
        })
    }

    async fn keys_health(&self) -> RemoteResult<KeysHealth> {
        let inner = self.admin(AdminCall::KeysHealth)?;
        let status = inner.admin.keys.clone().ok_or(RemoteError::NotFound)?;
        Ok(KeysHealth {
            active_version: status.active_version,
            cipher: status.cipher,
            rotation: status.rotation,
        })
    }

    async fn list_jobs(&self, query: JobQuery) -> RemoteResult<Page<Job>> {
        let inner = self.admin(AdminCall::ListJobs(query.clone()))?;
        let jobs: Vec<Job> = inner
            .admin
            .jobs
            .iter()
            .filter(|j| query.state.is_none_or(|s| j.state == s))
            .filter(|j| query.kind.as_ref().is_none_or(|k| j.kind == *k))
            .cloned()
            .collect();
        Ok(page_of(&jobs, query.page.as_deref()))
    }

    async fn requeue_job(&self, job: Uuid) -> RemoteResult<Job> {
        let mut inner = self.admin(AdminCall::RequeueJob(job))?;
        let found = inner.admin.jobs.iter_mut().find(|j| j.id == job);
        let job = found.ok_or(RemoteError::NotFound)?;
        if job.state != JobState::Dead {
            return Err(conflict("only dead jobs can be requeued"));
        }
        job.state = JobState::Queued;
        job.attempts = 0;
        Ok(job.clone())
    }

    async fn key_status(&self, _tenant: Option<Uuid>) -> RemoteResult<KeyStatus> {
        let inner = self.admin(AdminCall::KeyStatus)?;
        Ok(inner.admin.keys.clone().unwrap_or_else(data::keys))
    }

    async fn rotate_keys(&self) -> RemoteResult<Rotation> {
        let mut inner = self.admin(AdminCall::RotateKeys)?;
        let mut keys = inner.admin.keys.clone().unwrap_or_else(data::keys);
        if keys
            .rotation
            .as_ref()
            .is_some_and(|r| r.state == RotationState::Running)
        {
            return Err(conflict("a rotation is already running"));
        }
        let rotation = Rotation {
            from_version: keys.active_version,
            to_version: keys.active_version + 1,
            state: RotationState::Running,
            rewrapped: 0,
            started_at: at(24 * 60),
            finished_at: None,
        };
        keys.rotation = Some(rotation.clone());
        inner.admin.keys = Some(keys);
        Ok(rotation)
    }

    async fn shred(&self, shred: Shred) -> RemoteResult<()> {
        let mut inner = self.admin(AdminCall::Shred(shred))?;
        let tenant = inner.admin.keys.clone().unwrap_or_else(data::keys).tenant;
        if let Shred::Tenant { confirm } = shred
            && confirm != tenant
        {
            return Err(invalid("confirmTenantId does not match the tenant"));
        }
        inner.admin.shredded.push(shred);
        Ok(())
    }

    async fn list_groups(&self, page: Option<String>) -> RemoteResult<Page<Group>> {
        let inner = self.admin(AdminCall::ListGroups)?;
        Ok(page_of(&inner.admin.groups, page.as_deref()))
    }

    async fn create_group(&self, name: String) -> RemoteResult<Group> {
        let mut inner = self.admin(AdminCall::CreateGroup(name.clone()))?;
        if name.trim().is_empty() || name.len() > 100 {
            return Err(invalid("name must be 1 to 100 characters"));
        }
        if inner.admin.groups.iter().any(|g| g.name == name) {
            return Err(conflict(&format!("a group named `{name}` exists")));
        }
        let group = Group {
            id: inner.admin.id(),
            name,
            members: 0,
            created_by: "you".into(),
            created_at: at(24 * 60),
        };
        inner.admin.groups.push(group.clone());
        Ok(group)
    }

    async fn delete_group(&self, group: Uuid) -> RemoteResult<()> {
        let mut inner = self.admin(AdminCall::DeleteGroup(group))?;
        let before = inner.admin.groups.len();
        inner.admin.groups.retain(|g| g.id != group);
        inner.admin.members.retain(|(g, _)| *g != group);
        if inner.admin.groups.len() == before {
            return Err(RemoteError::NotFound);
        }
        Ok(())
    }

    async fn list_members(&self, group: Uuid, page: Option<String>) -> RemoteResult<Page<Member>> {
        let inner = self.admin(AdminCall::ListMembers(group))?;
        if !inner.admin.groups.iter().any(|g| g.id == group) {
            return Err(RemoteError::NotFound);
        }
        let members = inner.admin.members.iter().filter(|(g, _)| *g == group);
        let members: Vec<Member> = members.map(|(_, m)| m.clone()).collect();
        Ok(page_of(&members, page.as_deref()))
    }

    async fn add_member(&self, group: Uuid, subject: String) -> RemoteResult<Member> {
        let mut inner = self.admin(AdminCall::AddMember(group, subject.clone()))?;
        let admin = &mut inner.admin;
        let found = admin.groups.iter_mut().find(|g| g.id == group);
        let group_row = found.ok_or(RemoteError::NotFound)?;
        if subject.trim().is_empty() || subject.contains(char::is_whitespace) {
            return Err(invalid("subject must be a user's subject, without spaces"));
        }
        let member = Member {
            subject: subject.clone(),
            added_by: "you".into(),
            added_at: at(24 * 60),
        };
        if !admin
            .members
            .iter()
            .any(|(g, m)| *g == group && m.subject == subject)
        {
            group_row.members += 1;
            admin.members.push((group, member.clone()));
        }
        Ok(member)
    }

    async fn remove_member(&self, group: Uuid, subject: String) -> RemoteResult<()> {
        let mut inner = self.admin(AdminCall::RemoveMember(group, subject.clone()))?;
        let admin = &mut inner.admin;
        let before = admin.members.len();
        admin
            .members
            .retain(|(g, m)| !(*g == group && m.subject == subject));
        if admin.members.len() == before {
            return Err(RemoteError::NotFound);
        }
        if let Some(row) = admin.groups.iter_mut().find(|g| g.id == group) {
            row.members = row.members.saturating_sub(1);
        }
        Ok(())
    }

    async fn audit_log(
        &self,
        from: Option<i64>,
        page: Option<String>,
    ) -> RemoteResult<Page<AuditEntry>> {
        let inner = self.admin(AdminCall::AuditLog(from))?;
        let entries: Vec<AuditEntry> = inner
            .admin
            .audit
            .iter()
            .filter(|e| from.is_none_or(|from| e.seq >= from))
            .cloned()
            .collect();
        Ok(page_of(&entries, page.as_deref()))
    }

    async fn verify_log(&self, from: Option<i64>) -> RemoteResult<Verdict> {
        let inner = self.admin(AdminCall::VerifyLog(from))?;
        if let Some(verdict) = &inner.admin.verdict {
            return Ok(verdict.clone());
        }
        let checked = inner
            .admin
            .audit
            .iter()
            .filter(|e| from.is_none_or(|f| e.seq >= f));
        let count = checked.clone().count() as u64;
        Ok(Verdict {
            ok: true,
            entries_checked: count,
            checkpoints_checked: count / 16,
            checked_through: checked.map(|e| e.seq).max(),
            ..Verdict::default()
        })
    }

    async fn anchoring(&self) -> RemoteResult<Anchoring> {
        let inner = self.admin(AdminCall::Anchoring)?;
        Ok(inner.admin.anchoring.clone().unwrap_or(Anchoring {
            enabled: false,
            interval_minutes: 60,
            anchors: Vec::new(),
        }))
    }

    async fn set_anchoring(&self, enabled: bool, interval: u32) -> RemoteResult<Anchoring> {
        let mut inner = self.admin(AdminCall::SetAnchoring(enabled, interval))?;
        if !(15..=10_080).contains(&interval) {
            return Err(invalid("intervalMinutes must be 15 to 10080"));
        }
        let mut anchoring = inner.admin.anchoring.clone().unwrap_or(Anchoring {
            enabled,
            interval_minutes: interval,
            anchors: Vec::new(),
        });
        anchoring.enabled = enabled;
        anchoring.interval_minutes = interval;
        inner.admin.anchoring = Some(anchoring.clone());
        Ok(anchoring)
    }

    async fn export_audit(&self, path: &Path) -> RemoteResult<Exported> {
        let entries = self.admin(AdminCall::ExportAudit)?.admin.audit.clone();
        let mut text = String::new();
        for e in &entries {
            let _ = writeln!(text, "{{\"seq\":{},\"action\":\"{}\"}}", e.seq, e.action);
        }
        super::write_new(path, text.as_bytes())?;
        Ok(Exported {
            path: path.to_owned(),
            bytes: text.len() as u64,
            lines: entries.len() as u64,
        })
    }

    async fn egress(&self) -> RemoteResult<Egress> {
        Ok(self.admin(AdminCall::Egress)?.admin.egress.clone())
    }

    async fn set_egress(&self, hosts: Egress) -> RemoteResult<Egress> {
        let mut inner = self.admin(AdminCall::SetEgress(hosts.clone()))?;
        for host in hosts.iter().flatten() {
            check_host(host)?;
        }
        inner.admin.egress.clone_from(&hosts);
        Ok(hosts)
    }

    async fn list_webhooks(&self, page: Option<String>) -> RemoteResult<Page<Webhook>> {
        let inner = self.admin(AdminCall::ListWebhooks)?;
        Ok(page_of(&inner.admin.webhooks, page.as_deref()))
    }

    async fn create_webhook(&self, form: WebhookForm) -> RemoteResult<CreatedWebhook> {
        let mut inner = self.admin(AdminCall::CreateWebhook(form.clone()))?;
        check_url(&form.target_url)?;
        let id = inner.admin.id();
        let webhook = Webhook {
            id,
            owner: "you".into(),
            target_url: form.target_url,
            kinds: form.kinds,
            active: true,
            disabled_reason: None,
            failing_since: None,
        };
        inner.admin.webhooks.push(webhook.clone());
        Ok(CreatedWebhook {
            webhook,
            secret: format!("whsec_demo{:x}", id.as_u128()),
        })
    }

    async fn update_webhook(&self, id: Uuid, form: WebhookForm) -> RemoteResult<Webhook> {
        let mut inner = self.admin(AdminCall::UpdateWebhook(id))?;
        check_url(&form.target_url)?;
        let found = inner.admin.webhooks.iter_mut().find(|w| w.id == id);
        let webhook = found.ok_or(RemoteError::NotFound)?;
        webhook.target_url = form.target_url;
        webhook.kinds = form.kinds;
        if let Some(active) = form.active {
            webhook.active = active;
            webhook.disabled_reason = (!active).then(|| "owner".to_owned());
            webhook.failing_since = None;
        }
        Ok(webhook.clone())
    }

    async fn delete_webhook(&self, id: Uuid) -> RemoteResult<()> {
        let mut inner = self.admin(AdminCall::DeleteWebhook(id))?;
        let before = inner.admin.webhooks.len();
        inner.admin.webhooks.retain(|w| w.id != id);
        if inner.admin.webhooks.len() == before {
            return Err(RemoteError::NotFound);
        }
        Ok(())
    }

    async fn deliveries(&self, id: Uuid, page: Option<String>) -> RemoteResult<Page<Delivery>> {
        let inner = self.admin(AdminCall::Deliveries(id))?;
        let rows: Vec<Delivery> = inner
            .admin
            .deliveries
            .iter()
            .filter(|(w, _)| *w == id)
            .map(|(_, d)| d.clone())
            .collect();
        Ok(page_of(&rows, page.as_deref()))
    }

    async fn replay_webhook(&self, id: Uuid, from: String) -> RemoteResult<()> {
        let mut inner = self.admin(AdminCall::ReplayWebhook(id, from.clone()))?;
        inner.admin.replays.push((id, from));
        Ok(())
    }

    async fn list_hooks(&self, page: Option<String>) -> RemoteResult<Page<HookComponent>> {
        let inner = self.admin(AdminCall::ListHooks)?;
        Ok(page_of(&inner.admin.hooks, page.as_deref()))
    }

    async fn hook_runs(&self, id: Uuid) -> RemoteResult<Page<HookRun>> {
        let inner = self.admin(AdminCall::HookRuns(id))?;
        let runs = inner.admin.runs.iter().filter(|(h, _)| *h == id);
        let runs: Vec<HookRun> = runs.map(|(_, r)| r.clone()).collect();
        Ok(page_of(&runs, None))
    }

    async fn test_hook(&self, id: Uuid, sample: HookSample) -> RemoteResult<HookTest> {
        let inner = self.admin(AdminCall::TestHook(id))?;
        if !inner.admin.hooks.iter().any(|h| h.id == id) {
            return Err(RemoteError::NotFound);
        }
        let rejected = sample.body.contains("\"reject\"");
        Ok(HookTest {
            pre_commit: TestPhase {
                outcome: if rejected { "rejected" } else { "accepted" }.into(),
                reason: rejected.then(|| "the sample asks to be rejected".to_owned()),
                labels: vec!["reviewed".into()],
                logs: vec![format!(
                    "checked {} ({} bytes)",
                    sample.name,
                    sample.body.len()
                )],
                duration_ms: 12,
                fuel: 48_210,
                error: None,
            },
            post_commit: None,
        })
    }

    async fn upload_hook(&self, name: String, path: &Path) -> RemoteResult<HookComponent> {
        let bytes = std::fs::read(path).map_err(|error| RemoteError::Local {
            message: format!("{}: {error}", path.display()),
        })?;
        let mut inner = self.admin(AdminCall::UploadHook(name.clone()))?;
        if !bytes.starts_with(b"\0asm") {
            return Err(invalid("the file is not a WebAssembly component"));
        }
        let admin = &mut inner.admin;
        let latest = admin
            .hooks
            .iter()
            .filter(|h| h.name == name)
            .map(|h| h.version)
            .max();
        let version = latest.unwrap_or(0).saturating_add(1);
        let component = HookComponent {
            id: admin.id(),
            name,
            version,
            size: bytes.len() as u64,
            state: "staged".into(),
            created_at: at(24 * 60),
        };
        admin.hooks.push(component.clone());
        Ok(component)
    }

    async fn list_bindings(&self, page: Option<String>) -> RemoteResult<Page<HookBinding>> {
        let inner = self.admin(AdminCall::ListBindings)?;
        Ok(page_of(&inner.admin.bindings, page.as_deref()))
    }

    async fn change_binding(&self, id: Uuid, change: BindingChange) -> RemoteResult<HookBinding> {
        let mut inner = self.admin(AdminCall::ChangeBinding(id, change))?;
        let found = inner.admin.bindings.iter_mut().find(|b| b.id == id);
        let binding = found.ok_or(RemoteError::NotFound)?;
        match change {
            BindingChange::Enabled(on) => binding.enabled = on,
            BindingChange::FailOpen(on) => binding.fail_open = on,
        }
        Ok(binding.clone())
    }

    async fn delete_binding(&self, id: Uuid) -> RemoteResult<()> {
        let mut inner = self.admin(AdminCall::DeleteBinding(id))?;
        let before = inner.admin.bindings.len();
        inner.admin.bindings.retain(|b| b.id != id);
        if inner.admin.bindings.len() == before {
            return Err(RemoteError::NotFound);
        }
        Ok(())
    }

    async fn credits(&self, page: Option<String>) -> RemoteResult<Credits> {
        let inner = self.admin(AdminCall::Credits)?;
        Ok(Credits {
            balance: inner.admin.balance.clone(),
            ledger: page_of(&inner.admin.ledger, page.as_deref()),
        })
    }

    async fn pinning(&self) -> RemoteResult<Pinning> {
        Ok(self.admin(AdminCall::Pinning)?.admin.pinning.clone())
    }

    async fn set_pinning(&self, form: PinningForm) -> RemoteResult<Pinning> {
        let mut inner = self.admin(AdminCall::SetPinning)?;
        if !form.endpoint.starts_with("https://") {
            return Err(invalid("endpoint must be an https URL"));
        }
        let pinning = &mut inner.admin.pinning;
        pinning.endpoint = Some(form.endpoint);
        pinning.enabled = form.enabled;
        pinning.token_set |= form.token.is_some();
        pinning.updated_by = Some("you".into());
        Ok(pinning.clone())
    }

    async fn usage_overview(&self) -> RemoteResult<UsageOverview> {
        let inner = self.admin(AdminCall::UsageOverview)?;
        Ok(UsageOverview {
            usage: inner.usage.clone().ok_or(RemoteError::NotFound)?,
            ..inner.admin.plan.clone()
        })
    }

    async fn list_user_usage(&self, page: Option<String>) -> RemoteResult<Page<UserUsage>> {
        let inner = self.admin(AdminCall::ListUserUsage)?;
        Ok(page_of(&inner.admin.user_usage, page.as_deref()))
    }

    async fn set_cap(&self, subject: String, bytes: u64) -> RemoteResult<UserUsage> {
        let mut inner = self.admin(AdminCall::SetCap(subject.clone(), bytes))?;
        let user = capped_user(&mut inner, &subject)?;
        user.cap = Some(bytes);
        let figure = UsageFigure {
            used: user.used,
            limit: user.cap,
            ..UsageFigure::default()
        };
        user.level = level_of(&figure);
        Ok(user.clone())
    }

    async fn clear_cap(&self, subject: String) -> RemoteResult<()> {
        let mut inner = self.admin(AdminCall::ClearCap(subject.clone()))?;
        let user = capped_user(&mut inner, &subject)?;
        user.cap = None;
        user.level = 0;
        Ok(())
    }

    async fn refresh_plan(&self) -> RemoteResult<()> {
        self.admin(AdminCall::RefreshPlan).map(drop)
    }

    async fn list_policies(&self) -> RemoteResult<Vec<Policy>> {
        self.retention_policies()
    }

    async fn policy(&self, scope: PolicyScope) -> RemoteResult<Policy> {
        self.retention_policy(scope)
    }

    async fn preview_policy(
        &self,
        scope: PolicyScope,
        rules: Rules,
    ) -> RemoteResult<PolicyPreview> {
        self.previewed(scope, rules)
    }

    async fn put_policy(&self, change: PolicyChange) -> RemoteResult<PolicyOutcome> {
        self.policy_put(&change)
    }

    async fn cancel_policy_change(&self, scope: PolicyScope) -> RemoteResult<()> {
        self.change_cancelled(scope)
    }

    async fn list_holds(&self, lifted: bool, page: Option<String>) -> RemoteResult<Page<Hold>> {
        self.held(lifted, page.as_deref())
    }

    async fn place_hold(&self, hold: NewHold) -> RemoteResult<HoldChange> {
        self.placed(&hold)
    }

    async fn hold_targets(
        &self,
        hold: Uuid,
        page: Option<String>,
    ) -> RemoteResult<Page<HeldTarget>> {
        self.held_targets(hold, page.as_deref())
    }

    async fn add_hold_targets(&self, hold: Uuid, targets: Vec<HoldOn>) -> RemoteResult<HoldChange> {
        self.targets_added(hold, &targets)
    }

    async fn lift_hold(&self, hold: Uuid, name: String, reason: String) -> RemoteResult<Hold> {
        self.lifted(hold, &name, reason)
    }

    async fn list_aliases(&self, page: Option<String>) -> RemoteResult<Page<BucketAlias>> {
        let inner = self.admin(AdminCall::ListAliases)?;
        Ok(page_of(&inner.admin.aliases, page.as_deref()))
    }

    async fn create_alias(&self, name: String, folder: Uuid) -> RemoteResult<BucketAlias> {
        let mut inner = self.admin(AdminCall::CreateAlias(name.clone()))?;
        let valid = (3..=63).contains(&name.len())
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !valid {
            return Err(invalid(
                "name must be 3 to 63 lowercase letters, digits or hyphens",
            ));
        }
        if inner.admin.aliases.iter().any(|a| a.name == name) {
            return Err(conflict(&format!("the alias `{name}` exists")));
        }
        let alias = BucketAlias {
            name,
            folder,
            created_by: "you".into(),
            created_at: at(24 * 60),
        };
        inner.admin.aliases.push(alias.clone());
        Ok(alias)
    }

    async fn delete_alias(&self, name: String) -> RemoteResult<()> {
        let mut inner = self.admin(AdminCall::DeleteAlias(name.clone()))?;
        let before = inner.admin.aliases.len();
        inner.admin.aliases.retain(|a| a.name != name);
        if inner.admin.aliases.len() == before {
            return Err(RemoteError::NotFound);
        }
        Ok(())
    }

    async fn list_keys(&self, page: Option<String>) -> RemoteResult<Page<AccessKey>> {
        let inner = self.admin(AdminCall::ListKeys)?;
        Ok(page_of(&inner.admin.keys_issued, page.as_deref()))
    }

    async fn create_key(&self, key: NewAccessKey) -> RemoteResult<CreatedKey> {
        let mut inner = self.admin(AdminCall::CreateKey(key.label.clone()))?;
        if key.label.trim().is_empty() || key.label.len() > 100 {
            return Err(invalid("label must be 1 to 100 characters"));
        }
        let serial = inner.admin.id().as_u128();
        let created = AccessKey {
            id: format!("RDK{serial:08X}"),
            kind: key.kind,
            label: key.label,
            read_only: key.read_only,
            created_at: at(24 * 60),
            last_used_at: None,
            expires_at: None,
        };
        inner.admin.keys_issued.push(created.clone());
        Ok(CreatedKey {
            key: created,
            secret: format!("rds_demo_secret_{serial:x}"),
        })
    }

    async fn revoke_key(&self, id: String) -> RemoteResult<()> {
        let mut inner = self.admin(AdminCall::RevokeKey(id.clone()))?;
        let before = inner.admin.keys_issued.len();
        inner.admin.keys_issued.retain(|k| k.id != id);
        if inner.admin.keys_issued.len() == before {
            return Err(RemoteError::NotFound);
        }
        Ok(())
    }

    async fn list_sites(&self, page: Option<String>) -> RemoteResult<Page<Site>> {
        let inner = self.admin(AdminCall::ListSites)?;
        Ok(page_of(&inner.admin.sites, page.as_deref()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn demo() -> FakeRemote {
        let fake = FakeRemote::demo();
        fake.lock().admin = FakeAdmin::default();
        super::demo(&fake);
        fake
    }

    #[tokio::test]
    async fn only_dead_jobs_are_requeued() {
        let fake = demo();
        let dead = fake.add_job("thumbnail", JobState::Dead, Some("boom"));
        let queued = fake.add_job("thumbnail", JobState::Queued, None);
        assert_eq!(
            fake.requeue_job(dead).await.unwrap().state,
            JobState::Queued
        );
        assert!(matches!(
            fake.requeue_job(queued).await,
            Err(RemoteError::Rejected { status: 409, .. })
        ));
    }

    #[tokio::test]
    async fn jobs_filter_by_state_and_kind_and_page() {
        let fake = demo();
        for _ in 0..(PAGE + 3) {
            fake.add_job("scan", JobState::Dead, None);
        }
        let query = JobQuery {
            state: Some(JobState::Dead),
            kind: Some("scan".into()),
            page: None,
        };
        let first = fake.list_jobs(query.clone()).await.unwrap();
        assert_eq!(first.rows.len(), PAGE);
        let rest = fake
            .list_jobs(JobQuery {
                page: first.next,
                ..query
            })
            .await
            .unwrap();
        assert_eq!((rest.rows.len(), rest.next), (3, None));
    }

    #[tokio::test]
    async fn a_tenant_shred_needs_the_tenant_id() {
        let fake = demo();
        let tenant = fake.key_status(None).await.unwrap().tenant;
        let wrong = Shred::Tenant {
            confirm: Uuid::nil(),
        };
        assert!(fake.shred(wrong).await.is_err());
        fake.shred(Shred::Tenant { confirm: tenant }).await.unwrap();
        assert_eq!(fake.shredded(), [Shred::Tenant { confirm: tenant }]);
    }

    #[tokio::test]
    async fn names_are_checked_like_the_server_does() {
        let fake = demo();
        assert!(matches!(
            fake.create_group("finance".into()).await,
            Err(RemoteError::Rejected { status: 409, .. })
        ));
        assert!(
            fake.set_egress(Some(vec!["Bad Host".into()]))
                .await
                .is_err()
        );
        assert!(
            fake.create_webhook(WebhookForm {
                target_url: "http://x".into(),
                kinds: Vec::new(),
                active: None,
            })
            .await
            .is_err()
        );
        assert!(fake.create_alias("A".into(), Uuid::nil()).await.is_err());
    }

    #[tokio::test]
    async fn an_export_never_overwrites_a_file() {
        let fake = demo();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.jsonl");
        let exported = fake.export_audit(&path).await.unwrap();
        assert_eq!(exported.lines, fake.lock().admin.audit.len() as u64);
        assert!(matches!(
            fake.export_audit(&path).await,
            Err(RemoteError::Local { .. })
        ));
    }
}
