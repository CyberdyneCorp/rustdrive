//! The tenant-admin area over the REST API: each method takes the session's client from
//! `HttpRemote::client` and maps the answer to the view models of `types.rs` (`convert.rs`).
//! Tested against the real `/v1` router over the application's fakes
//! (`crate::remote::http::test_server`).

mod convert;
mod retention;
#[cfg(test)]
mod tests;

use std::path::Path;

use async_trait::async_trait;
use rustdrive_client::types::PageQuery;
use rustdrive_client::types::access_keys::CreateAccessKeyRequest;
use rustdrive_client::types::admin::{
    AuditQuery, JobState as ApiJobState, ListJobsQuery, ShredRequest, ShredTarget,
    VerifyAuditRequest,
};
use rustdrive_client::types::anchoring::PutAnchoring;
use rustdrive_client::types::bucket_aliases::CreateBucketAliasRequest;
use rustdrive_client::types::egress::EgressAllowlist;
use rustdrive_client::types::hooks::{TestHookQuery, UpdateHookBindingRequest, UploadHookQuery};
use rustdrive_client::types::sharing::CreateGroupRequest;
use rustdrive_client::types::storage::PutRemotePinning;
use rustdrive_client::types::usage::{ListUserUsageQuery, PutCapRequest};
use rustdrive_client::types::webhooks::{
    CreateWebhookRequest, ReplayWebhookQuery, UpdateWebhookRequest, WebhookFilter,
};
use time::OffsetDateTime;
use uuid::Uuid;

use super::export::NewFile;
use super::types::{
    AccessKey, Anchoring, AuditEntry, BindingChange, BucketAlias, CreatedKey, CreatedWebhook,
    Credits, Delivery, Egress, Exported, Group, HeldTarget, Hold, HoldChange, HoldOn, HookBinding,
    HookComponent, HookRun, HookSample, HookTest, Job, JobQuery, JobsHealth, KeyStatus, KeysHealth,
    Member, NewAccessKey, NewHold, Page, Pinning, PinningForm, Policy, PolicyChange, PolicyOutcome,
    PolicyPreview, PolicyScope, Rotation, Rules, Shred, Site, UsageOverview, UserUsage, Verdict,
    Webhook, WebhookForm,
};
use super::{AdminRemote, local};
use crate::remote::RemoteResult;
use crate::remote::http::HttpRemote;

/// Rows per page asked of the server.
const PAGE_SIZE: u16 = 100;

fn page(token: Option<String>) -> PageQuery {
    PageQuery {
        page_size: Some(PAGE_SIZE),
        page_token: token,
    }
}

fn mapped<A, T>(rows: Vec<A>, next: Option<String>, map: impl FnMut(A) -> T) -> Page<T> {
    Page {
        rows: rows.into_iter().map(map).collect(),
        next,
    }
}

fn filter(kinds: Vec<String>) -> WebhookFilter {
    WebhookFilter {
        kinds,
        ..WebhookFilter::default()
    }
}

#[async_trait]
impl AdminRemote for HttpRemote {
    /// One page of dead and one of queued jobs: past a page the tile says "100+". K5's
    /// `pageSize=1` would only tell whether any exist; a count up to 100 is what the tile shows.
    async fn jobs_health(&self) -> RemoteResult<JobsHealth> {
        let client = self.client().await?;
        let first = |state| ListJobsQuery {
            state: Some(state),
            page_size: Some(PAGE_SIZE),
            ..ListJobsQuery::default()
        };
        let dead = client.list_jobs(&first(ApiJobState::Dead)).await?;
        let queued = client.list_jobs(&first(ApiJobState::Queued)).await?;
        Ok(convert::jobs_health(
            &dead,
            &queued,
            OffsetDateTime::now_utc(),
        ))
    }

    async fn keys_health(&self) -> RemoteResult<KeysHealth> {
        let status = self.client().await?.key_status().await?;
        Ok(convert::keys_health(status))
    }

    async fn list_jobs(&self, query: JobQuery) -> RemoteResult<Page<Job>> {
        let query = ListJobsQuery {
            state: query.state.map(convert::api_job_state),
            kind: query.kind,
            page_size: Some(PAGE_SIZE),
            page_token: query.page,
        };
        let list = self.client().await?.list_jobs(&query).await?;
        Ok(mapped(list.jobs, list.next_page_token, convert::job))
    }

    async fn requeue_job(&self, job: Uuid) -> RemoteResult<Job> {
        let job = self.client().await?.requeue_job(job).await?;
        Ok(convert::job(job))
    }

    async fn key_status(&self, tenant: Option<Uuid>) -> RemoteResult<KeyStatus> {
        let client = self.client().await?;
        let tenant = match tenant {
            Some(tenant) => tenant,
            None => client.get_me().await?.tenant_id,
        };
        let status = client.key_status().await?;
        Ok(KeyStatus {
            tenant,
            cipher: status.cipher,
            active_version: status.active_kek_version,
            rotation: status.rotation.as_ref().map(convert::rotation),
        })
    }

    async fn rotate_keys(&self) -> RemoteResult<Rotation> {
        let rotation = self.client().await?.rotate_keys().await?;
        Ok(convert::rotation(&rotation))
    }

    async fn shred(&self, shred: Shred) -> RemoteResult<()> {
        let request = match shred {
            Shred::Tenant { confirm } => ShredRequest {
                target: ShredTarget::Tenant,
                version_id: None,
                confirm_tenant_id: Some(confirm),
            },
            Shred::Blob { version } => ShredRequest {
                target: ShredTarget::Blob,
                version_id: Some(version),
                confirm_tenant_id: None,
            },
        };
        Ok(self.client().await?.shred_keys(&request).await?)
    }

    async fn list_groups(&self, token: Option<String>) -> RemoteResult<Page<Group>> {
        let list = self.client().await?.list_groups(&page(token)).await?;
        Ok(mapped(list.groups, list.next_page_token, convert::group))
    }

    async fn create_group(&self, name: String) -> RemoteResult<Group> {
        let request = CreateGroupRequest { name };
        let group = self.client().await?.create_group(&request).await?;
        Ok(convert::group(group))
    }

    async fn delete_group(&self, group: Uuid) -> RemoteResult<()> {
        Ok(self.client().await?.delete_group(group).await?)
    }

    async fn list_members(&self, group: Uuid, token: Option<String>) -> RemoteResult<Page<Member>> {
        let client = self.client().await?;
        let list = client.list_group_members(group, &page(token)).await?;
        Ok(mapped(list.members, list.next_page_token, convert::member))
    }

    async fn add_member(&self, group: Uuid, subject: String) -> RemoteResult<Member> {
        let client = self.client().await?;
        let member = client.put_group_member(group, &subject).await?;
        Ok(convert::member(member))
    }

    async fn remove_member(&self, group: Uuid, subject: String) -> RemoteResult<()> {
        let client = self.client().await?;
        Ok(client.remove_group_member(group, &subject).await?)
    }

    async fn audit_log(
        &self,
        from: Option<i64>,
        token: Option<String>,
    ) -> RemoteResult<Page<AuditEntry>> {
        let query = AuditQuery {
            from,
            page_size: Some(PAGE_SIZE),
            page_token: token,
        };
        let list = self.client().await?.list_audit(&query).await?;
        Ok(mapped(
            list.entries,
            list.next_page_token,
            convert::audit_entry,
        ))
    }

    async fn verify_log(&self, from: Option<i64>) -> RemoteResult<Verdict> {
        let request = VerifyAuditRequest {
            from,
            ..VerifyAuditRequest::default()
        };
        let report = self.client().await?.verify_audit(&request).await?;
        Ok(convert::verdict(report))
    }

    async fn anchoring(&self) -> RemoteResult<Anchoring> {
        let client = self.client().await?;
        let anchoring = client.get_audit_anchoring(&page(None)).await?;
        Ok(convert::anchoring(anchoring))
    }

    async fn set_anchoring(&self, enabled: bool, interval: u32) -> RemoteResult<Anchoring> {
        let settings = PutAnchoring {
            enabled,
            interval_minutes: interval,
        };
        let anchoring = self.client().await?.put_audit_anchoring(&settings).await?;
        Ok(convert::anchoring(anchoring))
    }

    async fn export_audit(&self, path: &Path) -> RemoteResult<Exported> {
        let mut stream = self
            .client()
            .await?
            .export_audit(&AuditQuery::default())
            .await?;
        // A failure midway drops `file`, which removes what was written.
        let mut file = NewFile::create(path)?;
        let (mut bytes, mut lines) = (0_u64, 0_u64);
        while let Some(chunk) = stream.chunk().await? {
            file.write(&chunk)?;
            bytes += chunk.len() as u64;
            lines += newlines(&chunk);
        }
        file.finish()?;
        Ok(Exported {
            path: path.to_owned(),
            bytes,
            lines,
        })
    }

    async fn egress(&self) -> RemoteResult<Egress> {
        Ok(self.client().await?.get_egress_allowlist().await?.hosts)
    }

    async fn set_egress(&self, hosts: Egress) -> RemoteResult<Egress> {
        let allowlist = EgressAllowlist { hosts };
        let stored = self
            .client()
            .await?
            .put_egress_allowlist(&allowlist)
            .await?;
        Ok(stored.hosts)
    }

    async fn list_webhooks(&self, token: Option<String>) -> RemoteResult<Page<Webhook>> {
        let list = self.client().await?.list_webhooks(&page(token)).await?;
        Ok(mapped(
            list.webhooks,
            list.next_page_token,
            convert::webhook,
        ))
    }

    async fn create_webhook(&self, form: WebhookForm) -> RemoteResult<CreatedWebhook> {
        let request = CreateWebhookRequest {
            target_url: form.target_url,
            filter: filter(form.kinds),
        };
        let created = self.client().await?.create_webhook(&request).await?;
        Ok(CreatedWebhook {
            webhook: convert::webhook(created.webhook),
            secret: created.secret,
        })
    }

    async fn update_webhook(&self, id: Uuid, form: WebhookForm) -> RemoteResult<Webhook> {
        let request = UpdateWebhookRequest {
            target_url: Some(form.target_url),
            filter: Some(filter(form.kinds)),
            active: form.active,
        };
        let webhook = self.client().await?.update_webhook(id, &request).await?;
        Ok(convert::webhook(webhook))
    }

    async fn delete_webhook(&self, id: Uuid) -> RemoteResult<()> {
        Ok(self.client().await?.delete_webhook(id).await?)
    }

    async fn deliveries(&self, id: Uuid, token: Option<String>) -> RemoteResult<Page<Delivery>> {
        let client = self.client().await?;
        let list = client.list_webhook_deliveries(id, &page(token)).await?;
        Ok(mapped(
            list.deliveries,
            list.next_page_token,
            convert::delivery,
        ))
    }

    async fn replay_webhook(&self, id: Uuid, from: String) -> RemoteResult<()> {
        let query = ReplayWebhookQuery { from };
        Ok(self.client().await?.replay_webhook(id, &query).await?)
    }

    async fn list_hooks(&self, token: Option<String>) -> RemoteResult<Page<HookComponent>> {
        let list = self
            .client()
            .await?
            .list_hook_components(&page(token))
            .await?;
        Ok(mapped(
            list.components,
            list.next_page_token,
            convert::component,
        ))
    }

    async fn hook_runs(&self, id: Uuid) -> RemoteResult<Page<HookRun>> {
        let list = self.client().await?.list_hook_runs(id, &page(None)).await?;
        Ok(mapped(list.runs, list.next_page_token, convert::run))
    }

    async fn test_hook(&self, id: Uuid, sample: HookSample) -> RemoteResult<HookTest> {
        let query = TestHookQuery {
            name: sample.name,
            mime_type: Some(sample.mime_type),
        };
        let client = self.client().await?;
        let result = client.test_hook_component(id, &query, sample.body).await?;
        Ok(HookTest {
            pre_commit: convert::phase(result.pre_commit),
            post_commit: result.post_commit.map(convert::phase),
        })
    }

    async fn upload_hook(&self, name: String, path: &Path) -> RemoteResult<HookComponent> {
        let wasm = std::fs::read(path).map_err(|e| local(path, &e))?;
        let query = UploadHookQuery { name };
        let client = self.client().await?;
        let component = client.upload_hook_component(&query, wasm).await?;
        Ok(convert::component(component))
    }

    async fn list_bindings(&self, token: Option<String>) -> RemoteResult<Page<HookBinding>> {
        let list = self
            .client()
            .await?
            .list_hook_bindings(&page(token))
            .await?;
        Ok(mapped(list.bindings, list.next_page_token, |b| {
            convert::binding(&b)
        }))
    }

    async fn change_binding(&self, id: Uuid, change: BindingChange) -> RemoteResult<HookBinding> {
        let mut request = UpdateHookBindingRequest::default();
        match change {
            BindingChange::Enabled(on) => request.enabled = Some(on),
            BindingChange::FailOpen(on) => request.fail_open = Some(on),
        }
        let client = self.client().await?;
        let binding = client.update_hook_binding(id, &request).await?;
        Ok(convert::binding(&binding))
    }

    async fn delete_binding(&self, id: Uuid) -> RemoteResult<()> {
        Ok(self.client().await?.delete_hook_binding(id).await?)
    }

    async fn credits(&self, token: Option<String>) -> RemoteResult<Credits> {
        let credits = self.client().await?.get_credits(&page(token)).await?;
        Ok(Credits {
            balance: credits.balance,
            ledger: mapped(credits.ledger, credits.next_page_token, convert::ledger),
        })
    }

    async fn pinning(&self) -> RemoteResult<Pinning> {
        let settings = self.client().await?.get_remote_pinning().await?;
        Ok(convert::pinning(settings))
    }

    async fn set_pinning(&self, form: PinningForm) -> RemoteResult<Pinning> {
        let settings = PutRemotePinning {
            endpoint: form.endpoint,
            token: form.token,
            enabled: form.enabled,
        };
        let stored = self.client().await?.put_remote_pinning(&settings).await?;
        Ok(convert::pinning(stored))
    }

    async fn list_aliases(&self, token: Option<String>) -> RemoteResult<Page<BucketAlias>> {
        let list = self
            .client()
            .await?
            .list_bucket_aliases(&page(token))
            .await?;
        Ok(mapped(list.aliases, list.next_page_token, convert::alias))
    }

    async fn create_alias(&self, name: String, folder: Uuid) -> RemoteResult<BucketAlias> {
        let request = CreateBucketAliasRequest {
            name,
            folder_id: folder,
        };
        let alias = self.client().await?.create_bucket_alias(&request).await?;
        Ok(convert::alias(alias))
    }

    async fn delete_alias(&self, name: String) -> RemoteResult<()> {
        Ok(self.client().await?.delete_bucket_alias(&name).await?)
    }

    async fn list_keys(&self, token: Option<String>) -> RemoteResult<Page<AccessKey>> {
        let list = self.client().await?.list_access_keys(&page(token)).await?;
        Ok(mapped(list.keys, list.next_page_token, convert::access_key))
    }

    async fn create_key(&self, key: NewAccessKey) -> RemoteResult<CreatedKey> {
        let request = CreateAccessKeyRequest {
            kind: convert::key_kind(key.kind),
            label: key.label,
            read_only: key.read_only,
            root_id: None,
            expires_at: None,
        };
        let created = self.client().await?.create_access_key(&request).await?;
        Ok(CreatedKey {
            key: convert::access_key(created.key),
            secret: created.secret,
        })
    }

    async fn revoke_key(&self, id: String) -> RemoteResult<()> {
        Ok(self.client().await?.revoke_access_key(&id).await?)
    }

    async fn list_sites(&self, token: Option<String>) -> RemoteResult<Page<Site>> {
        let list = self.client().await?.list_sites(&page(token)).await?;
        Ok(mapped(list.sites, list.next_page_token, convert::site))
    }

    async fn usage_overview(&self) -> RemoteResult<UsageOverview> {
        let usage = self.client().await?.get_admin_usage().await?;
        Ok(convert::usage_overview(usage))
    }

    async fn list_user_usage(&self, token: Option<String>) -> RemoteResult<Page<UserUsage>> {
        let query = ListUserUsageQuery {
            sort: None,
            page_size: Some(PAGE_SIZE),
            page_token: token,
        };
        let list = self.client().await?.list_user_usage(&query).await?;
        Ok(mapped(
            list.users,
            list.next_page_token,
            convert::user_usage,
        ))
    }

    async fn set_cap(&self, subject: String, bytes: u64) -> RemoteResult<UserUsage> {
        let request = PutCapRequest { cap_bytes: bytes };
        let user = self
            .client()
            .await?
            .put_user_cap(&subject, &request)
            .await?;
        Ok(convert::user_usage(user))
    }

    async fn clear_cap(&self, subject: String) -> RemoteResult<()> {
        Ok(self.client().await?.delete_user_cap(&subject).await?)
    }

    async fn refresh_plan(&self) -> RemoteResult<()> {
        Ok(self.client().await?.refresh_plan().await?)
    }

    async fn list_policies(&self) -> RemoteResult<Vec<Policy>> {
        retention::policies(self).await
    }

    async fn policy(&self, scope: PolicyScope) -> RemoteResult<Policy> {
        retention::get_policy(self, scope).await
    }

    async fn preview_policy(
        &self,
        scope: PolicyScope,
        rules: Rules,
    ) -> RemoteResult<PolicyPreview> {
        retention::preview(self, scope, rules).await
    }

    async fn put_policy(&self, change: PolicyChange) -> RemoteResult<PolicyOutcome> {
        retention::put_policy(self, change).await
    }

    async fn cancel_policy_change(&self, scope: PolicyScope) -> RemoteResult<()> {
        retention::cancel_change(self, scope).await
    }

    async fn list_holds(&self, lifted: bool, token: Option<String>) -> RemoteResult<Page<Hold>> {
        retention::holds(self, lifted, token).await
    }

    async fn place_hold(&self, hold: NewHold) -> RemoteResult<HoldChange> {
        retention::place(self, hold).await
    }

    async fn hold_targets(
        &self,
        hold: Uuid,
        token: Option<String>,
    ) -> RemoteResult<Page<HeldTarget>> {
        retention::targets(self, hold, token).await
    }

    async fn add_hold_targets(&self, hold: Uuid, targets: Vec<HoldOn>) -> RemoteResult<HoldChange> {
        retention::add_targets(self, hold, targets).await
    }

    async fn lift_hold(&self, hold: Uuid, name: String, reason: String) -> RemoteResult<Hold> {
        retention::lift(self, hold, name, reason).await
    }
}

/// The newlines in `chunk`.
#[expect(
    clippy::naive_bytecount,
    reason = "export chunks are small; not worth a dependency"
)]
fn newlines(chunk: &[u8]) -> u64 {
    chunk.iter().filter(|b| **b == b'\n').count() as u64
}
