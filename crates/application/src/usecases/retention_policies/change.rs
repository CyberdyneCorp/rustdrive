//! Changing a policy: the preview, the confirmed change and its cancellation.

use rustdrive_domain::retention::{PolicyRevision, PolicyRules, PolicyScope, TrashPeriod};
use rustdrive_domain::{ConfirmationAction, EventKind, NewEvent, PolicyId, Scope, Timestamp};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Policies, PolicyView, authorize, ensure_scope};
use crate::confirmations::{ConfirmRequest, Confirmations, IssuedToken};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::{DueContent, NewPolicyRevision, ScopePolicy, TrashRule};
use crate::usecases::Services;

/// What a change would do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyPreview {
    /// The scope's policy today.
    pub current: PolicyView,
    /// Content could go sooner, so the change needs `token` and waits for the delay.
    pub shortens: bool,
    /// When the change would apply if it were confirmed now.
    pub effective_at: Timestamp,
    /// What would be due in the scope by the new rules at this moment. Preserved content counts
    /// too, although it would stay.
    pub due: DueContent,
    /// Confirms this change; `None` when it needs no confirmation.
    pub token: Option<IssuedToken>,
}

/// A change of one scope's rules.
#[derive(Debug, Clone, Copy)]
pub struct SetPolicy<'a> {
    pub scope: PolicyScope,
    /// Replaces all the scope's rules; empty rules remove its policy.
    pub rules: PolicyRules,
    /// The preview's token; only a shortening needs it.
    pub confirmation: Option<&'a str>,
}

/// Says what giving `scope` the rules `rules` would do, and changes nothing. Fails as
/// [`super::get_policy`], and with 400 for rules out of their bounds.
pub async fn preview_policy(
    s: &Services,
    confirmations: &Confirmations,
    ctx: &RequestContext,
    scope: PolicyScope,
    rules: PolicyRules,
) -> Result<PolicyPreview, AppError> {
    authorize(s, ctx, "retention.policies.preview").await?;
    rules.ensure_valid()?;
    let now = s.clock.now();
    let mut tx = s.uow.begin().await?;
    ensure_scope(tx.as_mut(), ctx.tenant, scope).await?;
    let policies = Policies::load(s, tx.as_mut(), ctx.tenant, scope, now).await?;
    let shortens = shortens(&policies, scope, rules);
    // Counted by the queries the jobs run, with the change in force in a transaction that is
    // rolled back.
    let trial = revision(s, ctx, (scope, rules), (now, now));
    tx.retention().add_policy(&trial).await?;
    let rule = TrashRule {
        at: now,
        installation: s.settings.trash_retention,
    };
    let due = tx
        .retention_due()
        .due_content(ctx.tenant, scope, rule)
        .await?;
    tx.rollback().await?;
    let token = if shortens {
        let params = params(&policies, scope, rules);
        let request = confirm_request(ctx, scope, &params);
        Some(confirmations.issue(s, ctx, &request).await?)
    } else {
        None
    };
    Ok(PolicyPreview {
        current: PolicyView::of(&policies, scope),
        shortens,
        effective_at: effective_at(s, now, shortens)?,
        due,
        token,
    })
}

/// Stores the change as the scope's next revision, replacing one that waits for its time, and
/// returns the scope's policy. Rules already in force, with nothing waiting, store nothing.
/// Writes the audited `retention.policy_changed`.
///
/// Fails as [`preview_policy`], with 409 `confirmation_invalid` for a shortening without the
/// token of its preview, and with 409 `conflict` when another change came first.
pub async fn set_policy(
    s: &Services,
    ctx: &RequestContext,
    change: SetPolicy<'_>,
) -> Result<PolicyView, AppError> {
    authorize(s, ctx, "retention.policies.set").await?;
    ctx.require_scope(Scope::Write)?;
    let SetPolicy { scope, rules, .. } = change;
    rules.ensure_valid()?;
    let now = s.clock.now();
    let mut tx = s.uow.begin().await?;
    tx.retention().lock_exclusive(ctx.tenant).await?;
    ensure_scope(tx.as_mut(), ctx.tenant, scope).await?;
    let policies = Policies::load(s, tx.as_mut(), ctx.tenant, scope, now).await?;
    let before = policies.of(scope);
    if before.pending.is_none() && rules_in_force(&before) == rules {
        return Ok(PolicyView::of(&policies, scope));
    }
    let shortens = shortens(&policies, scope, rules);
    if shortens {
        let token = change
            .confirmation
            .ok_or_else(AppError::confirmation_invalid)?;
        let params = params(&policies, scope, rules);
        let request = confirm_request(ctx, scope, &params);
        Confirmations::redeem(tx.as_mut(), ctx, now, token, &request).await?;
    }
    let new = revision(
        s,
        ctx,
        (scope, rules),
        (now, effective_at(s, now, shortens)?),
    );
    let stored = tx.retention().add_policy(&new).await?;
    let event = changed(ctx, "set", scope)
        .change(
            "rules",
            rules_json(&rules_in_force(&before)),
            rules_json(&rules),
        )
        .field("revision", stored.revision)
        .field("effectiveAt", timestamp(stored.effective_at)?)
        .field("replaced", before.pending.map(|p| p.revision));
    tx.events().append(&event).await?;
    let policies = Policies::load(s, tx.as_mut(), ctx.tenant, scope, now).await?;
    tx.commit().await?;
    Ok(PolicyView::of(&policies, scope))
}

/// Cancels the scope's change that waits for its time, so the rules in force stay, and returns
/// the cancelled revision. 404 when none waits. Writes the audited `retention.policy_changed`.
pub async fn cancel_policy(
    s: &Services,
    ctx: &RequestContext,
    scope: PolicyScope,
) -> Result<PolicyRevision, AppError> {
    authorize(s, ctx, "retention.policies.cancel").await?;
    ctx.require_scope(Scope::Write)?;
    let now = s.clock.now();
    let mut tx = s.uow.begin().await?;
    tx.retention().lock_exclusive(ctx.tenant).await?;
    ensure_scope(tx.as_mut(), ctx.tenant, scope).await?;
    let before = tx.retention().policy(ctx.tenant, scope, now).await?;
    let cancelled = tx
        .retention()
        .cancel_pending_policy(ctx.tenant, scope, &ctx.subject, now)
        .await?
        .ok_or_else(AppError::not_found)?;
    let event = changed(ctx, "cancelled", scope)
        .change(
            "rules",
            rules_json(&cancelled.rules),
            rules_json(&rules_in_force(&before)),
        )
        .field("revision", cancelled.revision);
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok(cancelled)
}

/// Whether the change can delete sooner than the rules in force, or than those that will be in
/// force once the other scopes' waiting changes have come.
fn shortens(policies: &Policies, scope: PolicyScope, rules: PolicyRules) -> bool {
    [policies.now(), policies.later(scope)]
        .iter()
        .any(|map| map.is_shortened_by(scope, rules, policies.installation))
}

fn effective_at(s: &Services, now: Timestamp, shortens: bool) -> Result<Timestamp, AppError> {
    if !shortens {
        return Ok(now);
    }
    let delay = s.settings.retention.shorten_delay;
    let delay = time::Duration::try_from(delay).map_err(AppError::internal)?;
    Ok(now + delay)
}

fn rules_in_force(policy: &ScopePolicy) -> PolicyRules {
    let in_force = policy.in_force.as_ref();
    in_force.map_or_else(PolicyRules::default, |r| r.rules)
}

fn revision(
    s: &Services,
    ctx: &RequestContext,
    (scope, rules): (PolicyScope, PolicyRules),
    (created_at, effective_at): (Timestamp, Timestamp),
) -> NewPolicyRevision {
    NewPolicyRevision {
        id: PolicyId::from_uuid(s.ids.next()),
        tenant: ctx.tenant,
        scope,
        rules,
        effective_at,
        created_by: ctx.subject.clone(),
        created_at,
    }
}

/// What a token is bound to besides the tenant, the actor and the scope: the rules and every
/// policy's revisions, in force and waiting. A revision coming into force changes them too.
fn params(policies: &Policies, scope: PolicyScope, rules: PolicyRules) -> Value {
    let number = |r: &Option<PolicyRevision>| r.as_ref().map(|r| r.revision);
    let revisions: Vec<Value> = policies
        .all
        .iter()
        .map(|p| json!([scope_json(p.scope), number(&p.in_force), number(&p.pending)]))
        .collect();
    json!({
        "scope": scope_json(scope),
        "rules": rules_json(&rules),
        "revisions": revisions,
    })
}

fn confirm_request<'a>(
    ctx: &RequestContext,
    scope: PolicyScope,
    params: &'a Value,
) -> ConfirmRequest<'a> {
    let target: Uuid = scope
        .folder()
        .map_or_else(|| ctx.tenant.as_uuid(), |folder| folder.as_uuid());
    ConfirmRequest {
        action: ConfirmationAction::RetentionPolicy,
        target,
        params,
    }
}

fn changed(ctx: &RequestContext, change: &'static str, scope: PolicyScope) -> NewEvent {
    let by = Some(ctx.subject.clone());
    NewEvent::new(ctx.tenant, EventKind::RetentionPolicyChanged, by)
        .field("change", change)
        .field("scope", scope_json(scope))
}

/// `tenant`, or the folder's ID.
fn scope_json(scope: PolicyScope) -> Value {
    scope
        .folder()
        .map_or_else(|| json!("tenant"), |folder| json!(folder.to_string()))
}

fn rules_json(rules: &PolicyRules) -> Value {
    let trash = rules.trash.map(|trash| match trash {
        TrashPeriod::Days(days) => json!(days),
        TrashPeriod::Forever => json!("forever"),
    });
    json!({
        "trashDays": trash,
        "versionKeepLast": rules.version_keep_last,
        "versionKeepDays": rules.version_keep_days,
    })
}

fn timestamp(at: Timestamp) -> Result<String, AppError> {
    at.format(&time::format_description::well_known::Rfc3339)
        .map_err(AppError::internal)
}
