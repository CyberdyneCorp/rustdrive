//! Reading policies, with what applies and why.

use rustdrive_domain::retention::{EffectivePolicy, PolicyScope};

use super::{Policies, authorize, ensure_scope};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::ScopePolicy;
use crate::usecases::Services;

/// A scope's own policy, and the values it follows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyView {
    /// The revision in force (its rules are empty once the policy was removed) and the one
    /// waiting for its time; both `None` for a scope that never had a policy.
    pub policy: ScopePolicy,
    /// What applies now, rule by rule, with the policy each value comes from.
    pub effective: EffectivePolicy,
}

impl PolicyView {
    pub(super) fn of(policies: &Policies, scope: PolicyScope) -> Self {
        Self {
            policy: policies.of(scope),
            effective: policies.effective(scope),
        }
    }
}

/// The tenant's scopes with a policy, in force or waiting: the tenant first, always, then the
/// folders by ID.
pub async fn list_policies(
    s: &Services,
    ctx: &RequestContext,
) -> Result<Vec<PolicyView>, AppError> {
    authorize(s, ctx, "retention.policies.list").await?;
    let mut tx = s.uow.begin().await?;
    let tenant = PolicyScope::Tenant;
    let policies = Policies::load(s, tx.as_mut(), ctx.tenant, tenant, s.clock.now()).await?;
    tx.rollback().await?;
    let set = |p: &&ScopePolicy| {
        let in_force = p.in_force.as_ref().is_some_and(|r| !r.rules.is_empty());
        in_force || p.pending.is_some()
    };
    let folders = policies.all.iter().filter(set).map(|p| p.scope);
    let folders = folders.filter(|scope| *scope != tenant);
    Ok([tenant]
        .into_iter()
        .chain(folders)
        .map(|scope| PolicyView::of(&policies, scope))
        .collect())
}

/// One scope's policy and what applies there. 404 for a folder the tenant does not have, 400 for
/// a node that is not a folder.
pub async fn get_policy(
    s: &Services,
    ctx: &RequestContext,
    scope: PolicyScope,
) -> Result<PolicyView, AppError> {
    authorize(s, ctx, "retention.policies.get").await?;
    let mut tx = s.uow.begin().await?;
    ensure_scope(tx.as_mut(), ctx.tenant, scope).await?;
    let policies = Policies::load(s, tx.as_mut(), ctx.tenant, scope, s.clock.now()).await?;
    tx.rollback().await?;
    Ok(PolicyView::of(&policies, scope))
}
