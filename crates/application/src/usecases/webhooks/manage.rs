//! Subscriptions: create (the secret is returned once), list, get, update, delete; `PATCH
//! {active: true}` re-enables a disabled one (decisions C7, C8).
//!
//! - Writes need `rustdrive:write` and `drive.webhooks.manage` (403 otherwise, audited like any
//!   denial); reads need `rustdrive:read`.
//! - Only the owner, or a tenant admin acting with `rustdrive:admin`, sees or changes a
//!   subscription: anyone else, and an ID of another tenant, gets 404. An admin may disable,
//!   re-enable, delete and replay another user's subscription, never change its `targetUrl` or
//!   `filter` (404, as for an ID it cannot see): deliveries are authorized against the owner, so
//!   a retarget would send the owner's events to a receiver the admin chose.
//! - A filter's drives and folders must be readable by the caller (404 otherwise, as for any
//!   unreadable node); its kinds must be kinds the feed shows to readers (400).
//! - The target is checked by the egress guard at creation and on every change: a refused
//!   target is 422 `egress_blocked` naming only the block class, and a guard that cannot
//!   decide is 503, never an acceptance.
//! - The secret is sealed under the tenant KEK ([`crate::webhooks::secret`]) and only returned
//!   by [`create_webhook`]. A subscription receives only events after the safe watermark at its
//!   creation (`start_seq`).
//! - Every change writes a hidden, audited event in its transaction: `webhook.created`,
//!   `webhook.updated` (with the changed fields), `webhook.disabled` (reason `owner`),
//!   `webhook.deleted`. Events name the target's host, never its path or query.

use async_trait::async_trait;
use rustdrive_domain::{
    Access, DisabledReason, EgressAllowlist, EventKind, NewEvent, Permission, Role, Scope,
    TargetUrl, Webhook, WebhookFilter, WebhookId, WebhookStatus,
};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};
use crate::ports::{EgressClient, EgressError, EgressRequest, EgressResponse};
use crate::uow::Tx;
use crate::usecases::{Services, access};
use crate::webhooks::secret::{self, WebhookSecret};

/// Longest MIME pattern in a filter.
const MAX_MIME_LEN: usize = 255;

/// The egress client of a node that has no guard: nothing is sent and no check decides, so a
/// target change is 503 `unavailable` there, never an acceptance.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoEgress;

#[async_trait]
impl EgressClient for NoEgress {
    async fn send(&self, _request: EgressRequest) -> Result<EgressResponse, EgressError> {
        Err(EgressError::Network)
    }

    async fn check_target(&self, _: &str, _: &EgressAllowlist) -> Result<(), EgressError> {
        Err(EgressError::Network)
    }
}

/// A subscription to create, as the caller asked for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWebhook {
    pub target_url: String,
    pub filter: WebhookFilter,
}

/// A created subscription with the only copy of its secret.
#[derive(Debug, Clone)]
pub struct CreatedWebhook {
    pub webhook: Webhook,
    pub secret: WebhookSecret,
}

/// `PATCH /v1/webhooks/{id}`: only the fields present change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebhookPatch {
    pub target_url: Option<String>,
    pub filter: Option<WebhookFilter>,
    /// `false` disables (reason `owner`); `true` re-enables a disabled subscription and clears
    /// its failure window.
    pub active: Option<bool>,
}

/// Creates a subscription owned by the caller and writes `webhook.created`.
pub async fn create_webhook(
    s: &Services,
    egress: &dyn EgressClient,
    ctx: &RequestContext,
    cmd: NewWebhook,
) -> Result<CreatedWebhook, AppError> {
    authorize_write(s, ctx, "webhooks.create").await?;
    let target = TargetUrl::parse(cmd.target_url)?;
    check_filter(s, ctx, &cmd.filter).await?;
    check_target(s, egress, ctx, &target).await?;
    let id = WebhookId::from_uuid(s.ids.next());
    let secret = WebhookSecret::generate(&*s.kms).await?;
    let mut tx = s.uow.begin().await?;
    let sealed = secret::seal(&s.keys, tx.tenants(), (ctx.tenant, id), &secret).await?;
    let start_seq = tx.event_reader().safe_watermark().await?;
    let now = s.clock.now();
    let webhook = Webhook {
        id,
        tenant: ctx.tenant,
        owner: ctx.subject.clone(),
        target_url: target,
        filter: cmd.filter,
        sealed_secret: sealed.ciphertext,
        kek_version: sealed.kek_version,
        status: WebhookStatus::Active,
        disabled_reason: None,
        failing_since: None,
        start_seq,
        generation: 0,
        created_at: now,
        updated_at: now,
    };
    tx.webhooks().insert(&webhook).await?;
    tx.events()
        .append(&event(ctx, EventKind::WebhookCreated, &webhook))
        .await?;
    tx.commit().await?;
    Ok(CreatedWebhook { webhook, secret })
}

/// One page of the caller's subscriptions (a tenant admin's: every one), newest first.
pub async fn list_webhooks(
    s: &Services,
    ctx: &RequestContext,
    page: &PageRequest,
) -> Result<Page<Webhook>, AppError> {
    ctx.require_scope(Scope::Read)?;
    let owner = (!is_tenant_admin(ctx)).then_some(&ctx.subject);
    let mut tx = s.uow.begin().await?;
    let webhooks = tx.webhooks().list(ctx.tenant, owner, page).await?;
    tx.rollback().await?;
    Ok(webhooks)
}

/// The subscription, if the caller may see it (404 otherwise).
pub async fn get_webhook(
    s: &Services,
    ctx: &RequestContext,
    id: WebhookId,
) -> Result<Webhook, AppError> {
    ctx.require_scope(Scope::Read)?;
    let mut tx = s.uow.begin().await?;
    let webhook = visible(tx.as_mut(), ctx, id, Lock::No).await?;
    tx.rollback().await?;
    Ok(webhook)
}

/// Applies `patch` and writes `webhook.updated` and/or `webhook.disabled`. An empty patch, or
/// one that changes nothing, writes nothing and returns the subscription.
pub async fn update_webhook(
    s: &Services,
    egress: &dyn EgressClient,
    ctx: &RequestContext,
    id: WebhookId,
    patch: WebhookPatch,
) -> Result<Webhook, AppError> {
    authorize_write(s, ctx, "webhooks.update").await?;
    // An unknown or foreign subscription is 404 before anything is checked or resolved.
    let mut tx = s.uow.begin().await?;
    let current = visible(tx.as_mut(), ctx, id, Lock::No).await?;
    tx.rollback().await?;
    // The owner never changes, so this check needs no lock.
    require_owner_for_retarget(ctx, &current, &patch)?;
    let target = patch.target_url.map(TargetUrl::parse).transpose()?;
    if let Some(filter) = &patch.filter {
        check_filter(s, ctx, filter).await?;
    }
    if let Some(target) = &target {
        check_target(s, egress, ctx, target).await?;
    }
    let change = Change {
        target,
        filter: patch.filter,
        active: patch.active,
    };
    let mut tx = s.uow.begin().await?;
    let mut webhook = visible(tx.as_mut(), ctx, id, Lock::ForUpdate).await?;
    let applied = change.apply(&mut webhook);
    if applied.is_empty() {
        tx.rollback().await?;
        return Ok(webhook);
    }
    webhook.updated_at = s.clock.now();
    if !tx.webhooks().update(&webhook).await? {
        return Err(AppError::not_found());
    }
    record_changes(tx.as_mut(), ctx, &webhook, &applied).await?;
    tx.commit().await?;
    Ok(webhook)
}

/// Deletes the subscription with its delivery log and writes `webhook.deleted`.
pub async fn delete_webhook(
    s: &Services,
    ctx: &RequestContext,
    id: WebhookId,
) -> Result<(), AppError> {
    authorize_write(s, ctx, "webhooks.delete").await?;
    let mut tx = s.uow.begin().await?;
    let webhook = visible(tx.as_mut(), ctx, id, Lock::ForUpdate).await?;
    if !tx.webhooks().delete(ctx.tenant, id).await? {
        return Err(AppError::not_found());
    }
    tx.events()
        .append(&event(ctx, EventKind::WebhookDeleted, &webhook))
        .await?;
    tx.commit().await
}

/// `rustdrive:write` and `drive.webhooks.manage`; the denial is audited naming `operation`.
pub(super) async fn authorize_write(
    s: &Services,
    ctx: &RequestContext,
    operation: &'static str,
) -> Result<(), AppError> {
    ctx.require_scope(Scope::Write)?;
    access::require_permission_for(s, ctx, Permission::ManageWebhooks, Some(operation)).await
}

/// Whether [`visible`] reads the row with a lock held until the transaction ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Lock {
    No,
    ForUpdate,
}

/// The subscription if the caller is its owner or a tenant admin; 404 otherwise, exactly as
/// for an ID that does not exist.
pub(super) async fn visible(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    id: WebhookId,
    lock: Lock,
) -> Result<Webhook, AppError> {
    let row = match lock {
        Lock::No => tx.webhooks().get(ctx.tenant, id).await?,
        Lock::ForUpdate => tx.webhooks().get_for_update(ctx.tenant, id).await?,
    };
    row.filter(|w| w.owner == ctx.subject || is_tenant_admin(ctx))
        .ok_or_else(AppError::not_found)
}

/// Only the owner changes where a subscription sends and what it matches: anyone else (a tenant
/// admin) gets 404 for a patch naming `targetUrl` or `filter`.
fn require_owner_for_retarget(
    ctx: &RequestContext,
    webhook: &Webhook,
    patch: &WebhookPatch,
) -> Result<(), AppError> {
    let retargets = patch.target_url.is_some() || patch.filter.is_some();
    if retargets && webhook.owner != ctx.subject {
        return Err(AppError::not_found());
    }
    Ok(())
}

/// A tenant admin acting with the admin scope sees and changes every subscription.
fn is_tenant_admin(ctx: &RequestContext) -> bool {
    ctx.roles.contains(&Role::Admin) && ctx.has_scope(Scope::Admin)
}

/// The filter's shape (400), then the readability of its drives and folders (404).
async fn check_filter(
    s: &Services,
    ctx: &RequestContext,
    filter: &WebhookFilter,
) -> Result<(), AppError> {
    filter.validate()?;
    if let Some(bad) = filter.mime_types.iter().find(|m| !valid_mime_pattern(m)) {
        return Err(AppError::invalid(format!(
            "{bad:?} is not a MIME type (type/subtype or type/*)"
        )));
    }
    for drive in &filter.drives {
        access::authorize_drive(s, ctx, *drive, Access::Read).await?;
    }
    for folder in &filter.folders {
        access::authorize_node(s, ctx, *folder, Access::Read).await?;
    }
    Ok(())
}

/// `type/subtype` or `type/*`: printable ASCII without spaces, at most 255 characters.
fn valid_mime_pattern(pattern: &str) -> bool {
    let Some((kind, sub)) = pattern.split_once('/') else {
        return false;
    };
    let token = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_graphic() && b != b'/');
    pattern.len() <= MAX_MIME_LEN && token(kind) && token(sub)
}

/// Resolves and checks `target` against the egress rules and the tenant allowlist, without
/// connecting. A refusal is 422 `egress_blocked`; a guard that cannot decide is 503.
async fn check_target(
    s: &Services,
    egress: &dyn EgressClient,
    ctx: &RequestContext,
    target: &TargetUrl,
) -> Result<(), AppError> {
    let mut tx = s.uow.begin().await?;
    let allowlist = tx.egress_settings().allowlist(ctx.tenant).await?;
    tx.rollback().await?;
    match egress.check_target(target.as_str(), &allowlist).await {
        Ok(()) => Ok(()),
        Err(EgressError::Blocked(class)) => Err(AppError::egress_blocked(class)),
        Err(err) => Err(AppError::unavailable(
            "the webhook target could not be checked; try again",
        )
        .with_source(err)),
    }
}

/// What a patch asks for, its target already parsed and its filter checked.
struct Change {
    target: Option<TargetUrl>,
    filter: Option<WebhookFilter>,
    active: Option<bool>,
}

/// What a patch changed, for the events.
#[derive(Debug, Default)]
struct Applied {
    /// Changed fields other than a disable, as the API names them.
    updated: Vec<&'static str>,
    /// The owner disabled an active subscription.
    disabled: bool,
}

impl Applied {
    fn is_empty(&self) -> bool {
        self.updated.is_empty() && !self.disabled
    }
}

impl Change {
    fn apply(self, webhook: &mut Webhook) -> Applied {
        let mut applied = Applied::default();
        if let Some(target) = self.target.filter(|t| *t != webhook.target_url) {
            webhook.target_url = target;
            applied.updated.push("targetUrl");
        }
        if let Some(filter) = self.filter.filter(|f| *f != webhook.filter) {
            webhook.filter = filter;
            applied.updated.push("filter");
        }
        match (self.active, webhook.status) {
            (Some(false), WebhookStatus::Active) => {
                webhook.status = WebhookStatus::Disabled;
                webhook.disabled_reason = Some(DisabledReason::Owner);
                applied.disabled = true;
            }
            (Some(true), WebhookStatus::Disabled) => {
                webhook.status = WebhookStatus::Active;
                webhook.disabled_reason = None;
                webhook.failing_since = None;
                applied.updated.push("active");
            }
            _ => {}
        }
        applied
    }
}

/// Writes the events of an update; a disable also abandons the open deliveries.
async fn record_changes(
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    webhook: &Webhook,
    applied: &Applied,
) -> Result<(), AppError> {
    if !applied.updated.is_empty() {
        let updated = event(ctx, EventKind::WebhookUpdated, webhook)
            .field("changes", applied.updated.clone());
        tx.events().append(&updated).await?;
    }
    if applied.disabled {
        tx.webhook_deliveries()
            .abandon_open(webhook.tenant, webhook.id)
            .await?;
        let disabled = event(ctx, EventKind::WebhookDisabled, webhook)
            .field("reason", DisabledReason::Owner.as_str());
        tx.events().append(&disabled).await?;
    }
    Ok(())
}

/// The fields every subscription event carries: never the secret, the target's path or query.
pub(super) fn event(ctx: &RequestContext, kind: EventKind, webhook: &Webhook) -> NewEvent {
    NewEvent::new(ctx.tenant, kind, Some(ctx.subject.clone()))
        .field("subscription_id", webhook.id.to_string())
        .field("owner", webhook.owner.as_str())
        .field("target_host", webhook.target_url.host())
}

#[cfg(test)]
#[path = "manage_tests.rs"]
pub(crate) mod tests;
