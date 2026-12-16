//! Retention policies for tenant admins (retention R2 and R3).
//!
//! | Use case | What it does |
//! | --- | --- |
//! | [`list_policies`] | every scope's policy, with the values in force and where they come from |
//! | [`get_policy`] | one scope's, also one without a policy of its own |
//! | [`preview_policy`] | whether a change shortens, what it would make due, and the token confirming it |
//! | [`set_policy`] | stores a change; a shortening needs the token and waits for the delay |
//! | [`cancel_policy`] | drops the change that waits for its time |
//!
//! All need `drive.admin.retention` and the admin scope, the last two the write scope too; a
//! denial is 403 and an `authz.denied` event naming the operation. A drive's organizers have no
//! say: a policy deletes other people's content. A scope is the tenant or a folder (a drive is
//! its root folder); a folder of another tenant is 404.
//!
//! **What shortens.** A change is a shortening when anything at the scope, or at a policy below
//! it, could go sooner than by the rules in force now, or than by those in force once the changes
//! already waiting in other scopes have come. It is then refused without the token of a preview
//! of the same change (409 `confirmation_invalid`), and takes effect
//! `retention.shorten_delay_hours` later. Any other change applies at once.
//!
//! **The token** is bound to the tenant, the actor, the scope, the rules and the revisions of all
//! the tenant's policies, so it confirms nothing else, and nothing once a policy has changed.
//! It is used once and expires (`publishing.confirmation_ttl_seconds`).
//!
//! **Order.** A change takes the deletion lock exclusively, as a hold does: once it has
//! succeeded, every later deletion transaction sees the new rules.

mod change;
mod read;

#[cfg(test)]
mod tests;

pub use change::{PolicyPreview, SetPolicy, cancel_policy, preview_policy, set_policy};
pub use read::{PolicyView, get_policy, list_policies};

use rustdrive_domain::retention::{
    EffectivePolicy, PolicyMap, PolicyScope, ScopedRules, TrashPeriod,
};
use rustdrive_domain::{NodeId, NodeKind, Permission, Scope, TenantId, Timestamp};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::ScopePolicy;
use crate::uow::Tx;
use crate::usecases::{Services, access};

/// 403 without `drive.admin.retention` or the admin scope, recording the denial as `operation`.
async fn authorize(
    s: &Services,
    ctx: &RequestContext,
    operation: &'static str,
) -> Result<(), AppError> {
    ctx.require_scope(Scope::Admin)?;
    access::require_permission_for(s, ctx, Permission::AdminRetention, Some(operation)).await
}

/// Fails unless `scope` is the tenant or one of its folders.
async fn ensure_scope(
    tx: &mut dyn Tx,
    tenant: TenantId,
    scope: PolicyScope,
) -> Result<(), AppError> {
    let Some(folder) = scope.folder() else {
        return Ok(());
    };
    let node = tx.tree().get(tenant, folder).await?;
    match node.ok_or_else(AppError::not_found)?.kind {
        NodeKind::Folder => Ok(()),
        NodeKind::File | NodeKind::Shortcut { .. } => {
            Err(AppError::invalid("a retention policy belongs to a folder"))
        }
    }
}

/// The tenant's policies at a moment.
struct Policies {
    all: Vec<ScopePolicy>,
    /// The way up of every folder in `all`, and of the one asked about.
    places: Vec<Vec<NodeId>>,
    installation: TrashPeriod,
}

impl Policies {
    /// Reads the policies, with what resolving `scope` takes besides.
    async fn load(
        s: &Services,
        tx: &mut dyn Tx,
        tenant: TenantId,
        scope: PolicyScope,
        at: Timestamp,
    ) -> Result<Self, AppError> {
        let all = tx.retention().policies(tenant, at).await?;
        let mut folders: Vec<NodeId> = all.iter().filter_map(|p| p.scope.folder()).collect();
        folders.extend(scope.folder());
        Ok(Self {
            places: tx.retention().ways_up(tenant, &folders).await?,
            all,
            installation: TrashPeriod::of_installation(s.settings.trash_retention),
        })
    }

    fn of(&self, scope: PolicyScope) -> ScopePolicy {
        let found = self.all.iter().find(|p| p.scope == scope).cloned();
        found.unwrap_or(ScopePolicy {
            scope,
            in_force: None,
            pending: None,
        })
    }

    fn map(&self, rules: impl Fn(&ScopePolicy) -> Option<ScopedRules>) -> PolicyMap {
        PolicyMap::new(self.all.iter().filter_map(rules), self.places.clone())
    }

    /// The rules in force.
    fn now(&self) -> PolicyMap {
        self.map(in_force)
    }

    /// The rules once every change waiting in a scope other than `scope` has come.
    fn later(&self, scope: PolicyScope) -> PolicyMap {
        self.map(|p| match &p.pending {
            Some(pending) if p.scope != scope => Some(ScopedRules {
                scope: p.scope,
                rules: pending.rules,
            }),
            _ => in_force(p),
        })
    }

    fn effective(&self, scope: PolicyScope) -> EffectivePolicy {
        self.now().effective(scope, self.installation)
    }
}

fn in_force(policy: &ScopePolicy) -> Option<ScopedRules> {
    policy.in_force.as_ref().map(|revision| ScopedRules {
        scope: policy.scope,
        rules: revision.rules,
    })
}
