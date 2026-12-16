//! The tenant-admin area of [`crate::remote::Remote`] (decisions K6 and K9): the calls of the
//! Admin section's screens (`screens/admin/`). Everything of the area lives in this directory:
//!
//! - this trait, one method per call, each with a default body returning the module's
//!   `unsupported("<method>")`, so test doubles that cover other areas keep compiling;
//! - `types.rs`: the view models the screens see (never `rustdrive-api-types`);
//! - `fake.rs`: the in-memory answers, stored in [`fake::FakeAdmin`], with each call recorded as
//!   a [`fake::AdminCall`] and the demo install's data in [`fake::demo`];
//! - `http.rs`: the REST implementation over `rustdrive_client::Client`.
//!
//! Nothing here writes admin data to disk, except an audit export to the file the user named.

mod export;
pub mod fake;
mod http;
pub mod types;

use std::path::Path;

use async_trait::async_trait;
use uuid::Uuid;

use self::types::{
    AccessKey, Anchoring, AuditEntry, BindingChange, BucketAlias, CreatedKey, CreatedWebhook,
    Credits, Delivery, Egress, Exported, Group, HeldTarget, Hold, HoldChange, HoldOn, HookBinding,
    HookComponent, HookRun, HookSample, HookTest, Job, JobQuery, JobsHealth, KeyStatus, KeysHealth,
    Member, NewAccessKey, NewHold, Page, Pinning, PinningForm, Policy, PolicyChange, PolicyOutcome,
    PolicyPreview, PolicyScope, Rotation, Rules, Shred, Site, UsageOverview, UserUsage, Verdict,
    Webhook, WebhookForm,
};
use super::{RemoteResult, unsupported};

/// The tenant-admin calls. The server enforces every permission, role and scope; a refusal is
/// a [`crate::remote::RemoteError::Forbidden`]. `page` is the token of the page to read
/// (`None`: the first).
#[async_trait]
pub trait AdminRemote: Send + Sync {
    /// Home's Jobs tile: the dead count (`?state=dead`) and the queued backlog
    /// (`?state=queued`). Needs `drive.admin.jobs`.
    async fn jobs_health(&self) -> RemoteResult<JobsHealth> {
        unsupported("jobs_health")
    }

    /// `GET /v1/admin/keys`: the active KEK and the latest rotation. Needs `drive.admin.keys`.
    async fn keys_health(&self) -> RemoteResult<KeysHealth> {
        unsupported("keys_health")
    }

    // Jobs (`drive.admin.jobs`).
    async fn list_jobs(&self, _query: JobQuery) -> RemoteResult<Page<Job>> {
        unsupported("list_jobs")
    }
    async fn requeue_job(&self, _job: Uuid) -> RemoteResult<Job> {
        unsupported("requeue_job")
    }

    // Keys (`drive.admin.keys`).
    /// The key status; `tenant` is the tenant ID when the caller already knows it (from an
    /// earlier status), so it is not asked again.
    async fn key_status(&self, _tenant: Option<Uuid>) -> RemoteResult<KeyStatus> {
        unsupported("key_status")
    }
    async fn rotate_keys(&self) -> RemoteResult<Rotation> {
        unsupported("rotate_keys")
    }
    async fn shred(&self, _shred: Shred) -> RemoteResult<()> {
        unsupported("shred")
    }

    // Groups (`drive.admin.groups`).
    async fn list_groups(&self, _page: Option<String>) -> RemoteResult<Page<Group>> {
        unsupported("list_groups")
    }
    async fn create_group(&self, _name: String) -> RemoteResult<Group> {
        unsupported("create_group")
    }
    async fn delete_group(&self, _group: Uuid) -> RemoteResult<()> {
        unsupported("delete_group")
    }
    async fn list_members(
        &self,
        _group: Uuid,
        _page: Option<String>,
    ) -> RemoteResult<Page<Member>> {
        unsupported("list_members")
    }
    async fn add_member(&self, _group: Uuid, _subject: String) -> RemoteResult<Member> {
        unsupported("add_member")
    }
    async fn remove_member(&self, _group: Uuid, _subject: String) -> RemoteResult<()> {
        unsupported("remove_member")
    }

    // Audit (`drive.admin.audit`; anchoring also needs the admin role).
    async fn audit_log(
        &self,
        _from: Option<i64>,
        _page: Option<String>,
    ) -> RemoteResult<Page<AuditEntry>> {
        unsupported("audit_log")
    }
    async fn verify_log(&self, _from: Option<i64>) -> RemoteResult<Verdict> {
        unsupported("verify_log")
    }
    async fn anchoring(&self) -> RemoteResult<Anchoring> {
        unsupported("anchoring")
    }
    async fn set_anchoring(&self, _enabled: bool, _interval: u32) -> RemoteResult<Anchoring> {
        unsupported("set_anchoring")
    }
    /// Streams the log into a new file at `path`; never overwrites one.
    async fn export_audit(&self, _path: &Path) -> RemoteResult<Exported> {
        unsupported("export_audit")
    }

    // Egress allowlist (the admin role).
    async fn egress(&self) -> RemoteResult<Egress> {
        unsupported("egress")
    }
    async fn set_egress(&self, _hosts: Egress) -> RemoteResult<Egress> {
        unsupported("set_egress")
    }

    // Webhooks (`drive.webhooks.manage`).
    async fn list_webhooks(&self, _page: Option<String>) -> RemoteResult<Page<Webhook>> {
        unsupported("list_webhooks")
    }
    async fn create_webhook(&self, _form: WebhookForm) -> RemoteResult<CreatedWebhook> {
        unsupported("create_webhook")
    }
    async fn update_webhook(&self, _id: Uuid, _form: WebhookForm) -> RemoteResult<Webhook> {
        unsupported("update_webhook")
    }
    async fn delete_webhook(&self, _id: Uuid) -> RemoteResult<()> {
        unsupported("delete_webhook")
    }
    async fn deliveries(&self, _id: Uuid, _page: Option<String>) -> RemoteResult<Page<Delivery>> {
        unsupported("deliveries")
    }
    async fn replay_webhook(&self, _id: Uuid, _from: String) -> RemoteResult<()> {
        unsupported("replay_webhook")
    }

    // Hooks (`drive.admin.hooks`).
    async fn list_hooks(&self, _page: Option<String>) -> RemoteResult<Page<HookComponent>> {
        unsupported("list_hooks")
    }
    /// The component's newest runs; `next` says there are older ones.
    async fn hook_runs(&self, _id: Uuid) -> RemoteResult<Page<HookRun>> {
        unsupported("hook_runs")
    }
    async fn test_hook(&self, _id: Uuid, _sample: HookSample) -> RemoteResult<HookTest> {
        unsupported("test_hook")
    }
    /// Uploads the next version of component `name` from the local `.wasm` file at `path`.
    async fn upload_hook(&self, _name: String, _path: &Path) -> RemoteResult<HookComponent> {
        unsupported("upload_hook")
    }
    async fn list_bindings(&self, _page: Option<String>) -> RemoteResult<Page<HookBinding>> {
        unsupported("list_bindings")
    }
    async fn change_binding(&self, _id: Uuid, _change: BindingChange) -> RemoteResult<HookBinding> {
        unsupported("change_binding")
    }
    async fn delete_binding(&self, _id: Uuid) -> RemoteResult<()> {
        unsupported("delete_binding")
    }

    // Credits (the admin role; read-only here).
    async fn credits(&self, _page: Option<String>) -> RemoteResult<Credits> {
        unsupported("credits")
    }

    // IPFS remote pinning (the admin role).
    async fn pinning(&self) -> RemoteResult<Pinning> {
        unsupported("pinning")
    }
    async fn set_pinning(&self, _form: PinningForm) -> RemoteResult<Pinning> {
        unsupported("set_pinning")
    }

    // Bucket aliases (the admin role).
    async fn list_aliases(&self, _page: Option<String>) -> RemoteResult<Page<BucketAlias>> {
        unsupported("list_aliases")
    }
    async fn create_alias(&self, _name: String, _folder: Uuid) -> RemoteResult<BucketAlias> {
        unsupported("create_alias")
    }
    async fn delete_alias(&self, _name: String) -> RemoteResult<()> {
        unsupported("delete_alias")
    }

    // The caller's access keys.
    async fn list_keys(&self, _page: Option<String>) -> RemoteResult<Page<AccessKey>> {
        unsupported("list_keys")
    }
    async fn create_key(&self, _key: NewAccessKey) -> RemoteResult<CreatedKey> {
        unsupported("create_key")
    }
    async fn revoke_key(&self, _id: String) -> RemoteResult<()> {
        unsupported("revoke_key")
    }

    // Sites.
    async fn list_sites(&self, _page: Option<String>) -> RemoteResult<Page<Site>> {
        unsupported("list_sites")
    }

    // Storage usage (`drive.admin.quotas`; a cap change also `rustdrive:write`).
    /// `GET /v1/admin/usage`.
    async fn usage_overview(&self) -> RemoteResult<UsageOverview> {
        unsupported("usage_overview")
    }
    /// `GET /v1/admin/usage/users`, most used first.
    async fn list_user_usage(&self, _page: Option<String>) -> RemoteResult<Page<UserUsage>> {
        unsupported("list_user_usage")
    }
    /// `PUT /v1/admin/usage/users/{subject}/cap`: the user's row with the new cap.
    async fn set_cap(&self, _subject: String, _bytes: u64) -> RemoteResult<UserUsage> {
        unsupported("set_cap")
    }
    /// `DELETE /v1/admin/usage/users/{subject}/cap`.
    async fn clear_cap(&self, _subject: String) -> RemoteResult<()> {
        unsupported("clear_cap")
    }
    /// `POST /v1/admin/usage/refresh-plan`: queues a plan sync of the organization.
    async fn refresh_plan(&self) -> RemoteResult<()> {
        unsupported("refresh_plan")
    }

    // Retention policies (`drive.admin.retention`; a change also `rustdrive:write`).
    /// Every scope with a policy, the organization's first.
    async fn list_policies(&self) -> RemoteResult<Vec<Policy>> {
        unsupported("list_policies")
    }
    async fn policy(&self, _scope: PolicyScope) -> RemoteResult<Policy> {
        unsupported("policy")
    }
    /// What giving `scope` these rules would do; changes nothing.
    async fn preview_policy(
        &self,
        _scope: PolicyScope,
        _rules: Rules,
    ) -> RemoteResult<PolicyPreview> {
        unsupported("preview_policy")
    }
    async fn put_policy(&self, _change: PolicyChange) -> RemoteResult<PolicyOutcome> {
        unsupported("put_policy")
    }
    /// Cancels the change of `scope` that waits for its time.
    async fn cancel_policy_change(&self, _scope: PolicyScope) -> RemoteResult<()> {
        unsupported("cancel_policy_change")
    }

    // Legal holds (`drive.admin.legal_hold`).
    /// Newest first; the lifted ones too with `lifted`.
    async fn list_holds(&self, _lifted: bool, _page: Option<String>) -> RemoteResult<Page<Hold>> {
        unsupported("list_holds")
    }
    async fn place_hold(&self, _hold: NewHold) -> RemoteResult<HoldChange> {
        unsupported("place_hold")
    }
    async fn hold_targets(
        &self,
        _hold: Uuid,
        _page: Option<String>,
    ) -> RemoteResult<Page<HeldTarget>> {
        unsupported("hold_targets")
    }
    async fn add_hold_targets(
        &self,
        _hold: Uuid,
        _targets: Vec<HoldOn>,
    ) -> RemoteResult<HoldChange> {
        unsupported("add_hold_targets")
    }
    /// Lifts a hold for good; `name` is its name as the person typed it.
    async fn lift_hold(&self, _hold: Uuid, _name: String, _reason: String) -> RemoteResult<Hold> {
        unsupported("lift_hold")
    }
}

/// Writes `bytes` to a new file at `path`, refusing to replace one that exists.
pub(crate) fn write_new(path: &Path, bytes: &[u8]) -> RemoteResult<()> {
    let mut file = export::NewFile::create(path)?;
    file.write(bytes)?;
    file.finish()
}

/// A local file error, naming the file.
pub(crate) fn local(path: &Path, error: &std::io::Error) -> super::RemoteError {
    super::RemoteError::Local {
        message: format!("{}: {error}", path.display()),
    }
}
