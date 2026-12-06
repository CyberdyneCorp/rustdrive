//! The phase-5 operations called with tenant A's IDs: A's subscriptions, components and
//! bindings are not found, a filter or binding naming A's folder is refused as not found
//! (decision C8: an unreadable node is 404), and the listings and the allowlist describe the
//! outsider's own tenant only.
//!
//! An operation that is still a contract-first stub is wrapped in [`stub`], which also accepts
//! 501 `not_implemented`. The stream that implements an operation (W2-SSE, W2-WEBHOOKS,
//! W2-HOOK-ADMIN, W2-EGRESS) removes its `stub` wrapper here, so the sweep then holds it to the
//! expectation (the webhook operations are implemented). Tenant A has no subscription,
//! component or binding yet, so the IDs used are fresh: they name nothing in either tenant
//! until those streams seed A.

use rustdrive_client::types::PageQuery;
use rustdrive_client::types::changes::WatchChangesQuery;
use rustdrive_client::types::egress::EgressAllowlist;
use rustdrive_client::types::hooks::{
    CreateHookBindingRequest, HookBindingFilter, HookBindingTrigger, TestHookQuery,
    UpdateHookBindingRequest, UploadHookQuery,
};
use rustdrive_client::types::webhooks::{
    CreateWebhookRequest, ReplayWebhookQuery, UpdateWebhookRequest, WebhookFilter,
};
use uuid::Uuid;

use super::{Attacker, Case, admin, no_leak, not_found, read};
use crate::tenant_a::TenantA;

/// A case whose route may still be a 501 stub.
fn stub(mut case: Case) -> Case {
    case.stub = true;
    case
}

/// A webhook write: an outsider without `drive.webhooks.manage` gets 403 `forbidden` first.
fn manage(mut case: Case) -> Case {
    case.permission = true;
    case
}

impl Attacker {
    pub(super) async fn phase_five(&self, a: &TenantA) -> Vec<Case> {
        let mut cases = self.webhook_cases(a).await;
        cases.extend(self.hook_cases(a).await);
        cases
    }

    async fn webhook_cases(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let page = PageQuery::default();
        let theirs = Uuid::now_v7();
        let into_a = CreateWebhookRequest {
            target_url: "https://hooks.example.com/probe".into(),
            filter: WebhookFilter {
                folder_ids: vec![a.folder],
                ..WebhookFilter::default()
            },
        };
        let retarget = UpdateWebhookRequest {
            target_url: Some("https://hooks.example.com/probe".into()),
            ..UpdateWebhookRequest::default()
        };
        let replay = ReplayWebhookQuery {
            from: self.cursor.clone(),
        };
        let watch = WatchChangesQuery {
            drive_id: Some(a.drive),
            ..WatchChangesQuery::default()
        };
        vec![
            stub(not_found(
                "watchChanges",
                "A's drive",
                read(c.watch_changes(&watch, None).await).await,
            )),
            no_leak("listWebhooks", c.list_webhooks(&page).await),
            manage(not_found(
                "createWebhook",
                "A's folder in the filter",
                c.create_webhook(&into_a).await,
            )),
            not_found(
                "getWebhook",
                "unknown subscription",
                c.get_webhook(theirs).await,
            ),
            manage(not_found(
                "updateWebhook",
                "unknown subscription",
                c.update_webhook(theirs, &retarget).await,
            )),
            manage(not_found(
                "deleteWebhook",
                "unknown subscription",
                c.delete_webhook(theirs).await,
            )),
            not_found(
                "listWebhookDeliveries",
                "unknown subscription",
                c.list_webhook_deliveries(theirs, &page).await,
            ),
            manage(not_found(
                "replayWebhook",
                "unknown subscription",
                c.replay_webhook(theirs, &replay).await,
            )),
        ]
    }

    async fn hook_cases(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let page = PageQuery::default();
        let theirs = Uuid::now_v7();
        let upload = UploadHookQuery {
            name: "probe".into(),
        };
        let test = TestHookQuery {
            name: "probe.txt".into(),
            mime_type: None,
        };
        let into_a = CreateHookBindingRequest {
            component_id: theirs,
            trigger: HookBindingTrigger::PreCommit,
            filter: HookBindingFilter {
                folder_id: Some(a.folder),
                ..HookBindingFilter::default()
            },
            priority: 0,
            enabled: true,
            fail_open: false,
        };
        let enable = UpdateHookBindingRequest {
            enabled: Some(true),
            ..UpdateHookBindingRequest::default()
        };
        vec![
            stub(admin(no_leak(
                "uploadHookComponent",
                c.upload_hook_component(&upload, &b"\0asm"[..]).await,
            ))),
            stub(admin(no_leak(
                "listHookComponents",
                c.list_hook_components(&page).await,
            ))),
            stub(admin(not_found(
                "getHookComponent",
                "unknown component",
                c.get_hook_component(theirs).await,
            ))),
            stub(admin(not_found(
                "testHookComponent",
                "unknown component",
                c.test_hook_component(theirs, &test, "probe").await,
            ))),
            stub(admin(not_found(
                "listHookRuns",
                "unknown component",
                c.list_hook_runs(theirs, &page).await,
            ))),
            stub(admin(no_leak(
                "listHookBindings",
                c.list_hook_bindings(&page).await,
            ))),
            stub(admin(not_found(
                "createHookBinding",
                "A's folder in the filter",
                c.create_hook_binding(&into_a).await,
            ))),
            stub(admin(not_found(
                "updateHookBinding",
                "unknown binding",
                c.update_hook_binding(theirs, &enable).await,
            ))),
            stub(admin(not_found(
                "deleteHookBinding",
                "unknown binding",
                c.delete_hook_binding(theirs).await,
            ))),
            stub(admin(no_leak(
                "getEgressAllowlist",
                c.get_egress_allowlist().await,
            ))),
            stub(admin(no_leak(
                "putEgressAllowlist",
                c.put_egress_allowlist(&EgressAllowlist { hosts: None })
                    .await,
            ))),
        ]
    }
}
