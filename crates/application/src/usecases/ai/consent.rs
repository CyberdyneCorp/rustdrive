//! An organization's consent to AI processing (AI2, AI17): what an admin is shown, and giving
//! and withdrawing it. Each needs the admin scope and `drive.admin.ai`; a denial is audited, and
//! so is every change (`ai.consent_changed`).
//!
//! A withdrawal hides every insight at once, because each read asks for a consent in force;
//! `ai.sweep` then deletes them within a minute or so. A consent given again before that first
//! finishes the deletion, so nothing the withdrawal ended comes back.

use rustdrive_domain::{
    AiConsent, AiProvider, ConsentState, EventKind, NewEvent, Permission, Scope, TenantId,
    Timestamp,
};
use time::{Duration, UtcOffset};

use super::purge::{PURGE_BATCH, PurgeCause, purge_insights};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::insights::AiSettings;
use crate::ports::AiDailyUsage;
use crate::uow::UnitOfWork;
use crate::usecases::{Services, access};

/// How many days of use the status shows, today included.
pub const USAGE_DAYS: i64 = 30;

/// What an admin sees before and after consenting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiStatus {
    /// Who would receive the files; `None` while the operator has the feature off. Consenting
    /// sends it back, so nobody consents to something they were not shown.
    pub provider: Option<AiProvider>,
    /// The operator's notice, in full.
    pub notice: String,
    /// `false`: files travel to the gateway unencrypted, which the admin must be told.
    pub encrypted_transport: bool,
    pub consent: Option<AiConsent>,
    /// Where the consent stands; `None` without one, or while the feature is off.
    pub state: Option<ConsentState>,
    pub daily_files: u32,
    /// The last [`USAGE_DAYS`] days on which something was used, oldest first.
    pub usage: Vec<AiDailyUsage>,
}

/// The organization's side of AI processing.
pub async fn status(s: &Services, ctx: &RequestContext) -> Result<AiStatus, AppError> {
    authorize(s, ctx, "ai.status").await?;
    tenant_status(&*s.uow, &s.settings.ai, ctx.tenant, s.clock.now()).await
}

/// [`status`] of `tenant` for the operator's command, which has no caller to authorize.
pub async fn tenant_status(
    uow: &dyn UnitOfWork,
    settings: &AiSettings,
    tenant: TenantId,
    now: Timestamp,
) -> Result<AiStatus, AppError> {
    let provider = settings.active_provider();
    let today = now.to_offset(UtcOffset::UTC).date();
    let since = today - Duration::days(USAGE_DAYS - 1);
    let mut tx = uow.begin().await?;
    let consent = tx.ai_consent().find(tenant).await?;
    let usage = tx.ai_usage().days(tenant, since, today).await?;
    tx.rollback().await?;
    Ok(AiStatus {
        state: provider.and_then(|p| consent.as_ref().map(|c| c.state(p))),
        provider: provider.cloned(),
        notice: settings.notice.clone(),
        encrypted_transport: settings.encrypted_transport,
        consent,
        daily_files: settings.daily_files_per_tenant,
        usage,
    })
}

/// Consents to `shown`, the provider and notice the admin read. `ai_off` while the operator has
/// the feature off; `conflict` when the operator changed either since. A consent in force stays
/// as it is.
pub async fn give_consent(
    s: &Services,
    ctx: &RequestContext,
    shown: &AiProvider,
) -> Result<AiStatus, AppError> {
    authorize(s, ctx, "ai.give_consent").await?;
    let provider = s.settings.ai.active_provider();
    let provider = provider.ok_or_else(AppError::ai_off)?;
    if shown != provider {
        return Err(AppError::conflict(
            "the provider or its notice changed; read the current notice first",
        ));
    }
    let mut tx = s.uow.begin().await?;
    let previous = tx.ai_consent().find(ctx.tenant).await?;
    drop(tx);
    let state = previous.map(|c| c.state(provider));
    if state == Some(ConsentState::InForce) {
        return status(s, ctx).await;
    }
    if state == Some(ConsentState::Withdrawn) {
        finish_withdrawal(s, ctx).await?;
    }
    let mut tx = s.uow.begin().await?;
    let consents = tx.ai_consent();
    consents
        .give(ctx.tenant, provider, &ctx.subject, s.clock.now())
        .await?;
    tx.events()
        .append(&changed(ctx, provider, "in_force"))
        .await?;
    tx.commit().await?;
    status(s, ctx).await
}

/// Withdraws the consent: from here on nothing is sent, shown or stored, whatever is under way.
/// Works while the operator has the feature off too. Without a consent nothing happens.
pub async fn withdraw_consent(s: &Services, ctx: &RequestContext) -> Result<AiStatus, AppError> {
    authorize(s, ctx, "ai.withdraw_consent").await?;
    let mut tx = s.uow.begin().await?;
    let consents = tx.ai_consent();
    let withdrawn = consents
        .withdraw(ctx.tenant, &ctx.subject, s.clock.now())
        .await?;
    if withdrawn && let Some(consent) = tx.ai_consent().find(ctx.tenant).await? {
        let event = changed(ctx, &consent.provider, "withdrawn");
        tx.events().append(&event).await?;
        tx.commit().await?;
    } else {
        // `status` opens a transaction of its own.
        drop(tx);
    }
    status(s, ctx).await
}

/// Deletes what a withdrawal left to `ai.sweep`. Nothing is added meanwhile: a result is stored
/// only under a consent in force.
async fn finish_withdrawal(s: &Services, ctx: &RequestContext) -> Result<(), AppError> {
    let mut tx = s.uow.begin().await?;
    let left = tx.insights().sources(ctx.tenant, None, 1).await?;
    drop(tx);
    if !left.is_empty() {
        let (tenant, cause) = (ctx.tenant, PurgeCause::Withdrawn);
        purge_insights(&*s.uow, tenant, &ctx.subject, cause, PURGE_BATCH).await?;
    }
    Ok(())
}

fn changed(ctx: &RequestContext, provider: &AiProvider, state: &str) -> NewEvent {
    let actor = Some(ctx.subject.clone());
    NewEvent::new(ctx.tenant, EventKind::AiConsentChanged, actor)
        .field("state", state)
        .field("provider", provider.id.as_str())
        .field("notice_sha256", provider.notice.to_string())
}

/// 403 without `drive.admin.ai` or the admin scope, recording the denial as `operation`.
async fn authorize(
    s: &Services,
    ctx: &RequestContext,
    operation: &'static str,
) -> Result<(), AppError> {
    ctx.require_scope(Scope::Admin)?;
    access::require_permission_for(s, ctx, Permission::AdminAi, Some(operation)).await
}
