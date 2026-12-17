//! `RetentionDue` over the fake state, with the rules of migration 1406. Like `PostgreSQL`, the
//! cross-tenant lists leave out tenants not `active` here.

use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::retention::{
    EffectivePolicy, PolicyScope, RuleSource, ScopedRules, TrashPeriod,
};
use rustdrive_domain::{Deletion, Node, NodeId, NodeKind, TenantId, Timestamp, Version};

use super::retention_repo::lineage;
use super::{FakeState, FakeTx};
use crate::error::AppError;
use crate::ports::{DueContent, ExpiredTrash, PrunableFiles, RetentionDue, TrashRule};

const DAY: Duration = Duration::from_hours(24);

/// The rules `node` follows at `at`.
fn effective(state: &FakeState, node: &Node, at: Timestamp, default: Duration) -> EffectivePolicy {
    let folders = lineage(state, node.tenant, node.id);
    let chain: Vec<ScopedRules> = folders
        .into_iter()
        .map(PolicyScope::Folder)
        .chain([PolicyScope::Tenant])
        .filter_map(|scope| {
            let in_force = state.retention.policy(node.tenant, scope, at).in_force?;
            let rules = in_force.rules;
            Some(ScopedRules { scope, rules })
        })
        .collect();
    EffectivePolicy::resolve(&chain, TrashPeriod::of_installation(default))
}

/// Whether `node`'s period in the trash is over for something trashed at `trashed_at`.
fn period_over(state: &FakeState, node: &Node, trashed_at: Timestamp, rule: TrashRule) -> bool {
    let trash = effective(state, node, rule.at, rule.installation).trash;
    let period = match (trash.source, trash.value) {
        (RuleSource::Installation, _) => rule.installation,
        (_, TrashPeriod::Days(days)) => DAY * days,
        (_, TrashPeriod::Forever) => return false,
    };
    trashed_at < rule.at - period
}

/// The trash item `node`, when it is one whose period, and that of every folder in it with a
/// trash rule, is over.
fn expired(state: &FakeState, node: &Node, rule: TrashRule) -> Option<ExpiredTrash> {
    let trash = node.trash.as_ref().filter(|t| t.root == node.id)?;
    let has_rule = |folder: &Node| {
        let scope = PolicyScope::Folder(folder.id);
        let policy = state.retention.policy(node.tenant, scope, rule.at);
        policy.in_force.is_some_and(|p| p.rules.trash.is_some())
    };
    let nodes = state.tree.nodes.values();
    let inside = nodes.filter(|n| n.trash.as_ref().is_some_and(|t| t.root == node.id));
    let over = inside
        .filter(|n| n.id == node.id || has_rule(n))
        .all(|n| period_over(state, n, trash.at, rule));
    over.then_some(ExpiredTrash {
        trashed_at: trash.at,
        tenant: node.tenant,
        node: node.id,
    })
}

/// The versions of `file`, newest first.
fn versions(state: &FakeState, file: NodeId) -> Vec<&Version> {
    let versions = state.versions.versions.values();
    let mut versions: Vec<&Version> = versions.filter(|v| v.node == file).collect();
    versions.sort_by_key(|v| std::cmp::Reverse(v.number));
    versions
}

/// The versions of `file` past every version rule it follows, oldest first.
fn due_versions(state: &FakeState, file: &Node, at: Timestamp) -> Vec<Version> {
    if file.kind != NodeKind::File || file.is_trashed() || state.tree.quarantined.contains(&file.id)
    {
        return Vec::new();
    }
    let policy = effective(state, file, at, Duration::ZERO);
    let (last, days) = (policy.version_keep_last, policy.version_keep_days);
    if last.is_none() && days.is_none() {
        return Vec::new();
    }
    let newest = versions(state, file.id);
    let kept = last.map_or(1, |l| l.value as usize);
    let replaced = newest.iter().zip(newest.iter().skip(1)).skip(kept - 1);
    let mut due: Vec<Version> = replaced
        .filter(|(next, _)| days.is_none_or(|d| next.created_at < at - DAY * d.value))
        .map(|(_, version)| (*version).clone())
        .filter(|v| !v.keep_forever && file.current_version != Some(v.id))
        .collect();
    due.reverse();
    due
}

impl FakeTx {
    fn active(&mut self, tenant: TenantId) -> bool {
        !self.state().residency.contains_key(&tenant)
    }

    /// Of `(tenant, node)`, those of active tenants that nothing preserves.
    fn deletable(&mut self, tenant: TenantId, node: NodeId) -> bool {
        self.active(tenant)
            && !self
                .coverage(tenant, Deletion::Automatic)
                .subtree_preserved(node)
    }
}

#[async_trait]
impl RetentionDue for FakeTx {
    async fn database_time(&mut self) -> Result<Timestamp, AppError> {
        Ok(self.now() + self.state().retention.database_ahead)
    }

    async fn active_holds(&mut self) -> Result<u64, AppError> {
        let state = self.state();
        let holds = state.retention.holds.values();
        let here = holds.filter(|h| h.is_active() && !state.residency.contains_key(&h.tenant));
        Ok(here.count() as u64)
    }

    async fn purging_nodes(
        &mut self,
        after: Option<(TenantId, NodeId)>,
        limit: u16,
    ) -> Result<Vec<(TenantId, NodeId)>, AppError> {
        let tree = &self.state().tree;
        let purging = tree.purging.iter().filter_map(|id| tree.nodes.get(id));
        let mut purging: Vec<(TenantId, NodeId)> = purging.map(|n| (n.tenant, n.id)).collect();
        purging.sort_unstable();
        purging.retain(|n| after.is_none_or(|a| *n > a) && self.deletable(n.0, n.1));
        purging.truncate(usize::from(limit));
        Ok(purging)
    }

    async fn expired_trash(
        &mut self,
        rule: TrashRule,
        after: Option<ExpiredTrash>,
        limit: u16,
    ) -> Result<Vec<ExpiredTrash>, AppError> {
        let state = self.state();
        let nodes = state.tree.nodes.values();
        let mut due: Vec<ExpiredTrash> = nodes
            .filter(|n| !state.tree.purging.contains(&n.id))
            .filter_map(|n| expired(state, n, rule))
            .filter(|item| after.is_none_or(|a| *item > a))
            .collect();
        due.sort_unstable();
        due.retain(|item| self.deletable(item.tenant, item.node));
        due.truncate(usize::from(limit));
        Ok(due)
    }

    async fn trash_expired(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        rule: TrashRule,
    ) -> Result<bool, AppError> {
        let state = self.state();
        let item = state.tree.find(tenant, node);
        Ok(item.and_then(|n| expired(state, n, rule)).is_some())
    }

    async fn tenants_with_version_rules(
        &mut self,
        at: Timestamp,
    ) -> Result<Vec<TenantId>, AppError> {
        let policies = self.state().retention.policies.iter();
        let mut tenants: Vec<TenantId> = policies
            .filter(|p| !p.cancelled && p.revision.effective_at <= at)
            .filter(|p| {
                let rules = p.revision.rules;
                rules.version_keep_last.is_some() || rules.version_keep_days.is_some()
            })
            .map(|p| p.revision.tenant)
            .collect();
        tenants.sort_unstable();
        tenants.dedup();
        tenants.retain(|t| self.active(*t));
        Ok(tenants)
    }

    async fn prunable_files(
        &mut self,
        tenant: TenantId,
        at: Timestamp,
        after: Option<NodeId>,
        limit: u16,
    ) -> Result<PrunableFiles, AppError> {
        let state = self.state();
        let files: Vec<NodeId> = state
            .tree
            .nodes
            .values()
            .filter(|n| n.tenant == tenant && after.is_none_or(|a| n.id > a))
            .filter(|n| versions(state, n.id).iter().any(|v| v.number > 1))
            .map(|n| n.id)
            .take(usize::from(limit))
            .collect();
        let mut page = PrunableFiles {
            due: Vec::new(),
            next: (files.len() == usize::from(limit))
                .then(|| files.last().copied())
                .flatten(),
        };
        for file in files {
            if !self.due_versions(tenant, file, at, 1).await?.is_empty() {
                page.due.push(file);
            }
        }
        Ok(page)
    }

    async fn due_versions(
        &mut self,
        tenant: TenantId,
        file: NodeId,
        at: Timestamp,
        limit: u16,
    ) -> Result<Vec<Version>, AppError> {
        let state = self.state();
        let file = state.tree.find(tenant, file);
        let mut due = file.map_or_else(Vec::new, |f| due_versions(state, f, at));
        let coverage = self.coverage(tenant, Deletion::Automatic);
        due.retain(|v| !coverage.version_preserved(v));
        due.truncate(usize::from(limit));
        Ok(due)
    }

    async fn due_content(
        &mut self,
        tenant: TenantId,
        scope: PolicyScope,
        rule: TrashRule,
    ) -> Result<DueContent, AppError> {
        let state = self.state();
        let within = |node: NodeId, place: NodeId| lineage(state, tenant, node).contains(&place);
        let mut content = DueContent::default();
        for node in state.tree.nodes.values().filter(|n| n.tenant == tenant) {
            let below = scope.folder().is_none_or(|folder| within(node.id, folder));
            let around = scope.folder().is_some_and(|folder| within(folder, node.id));
            let purging = state.tree.purging.contains(&node.id);
            if (below || around) && !purging && expired(state, node, rule).is_some() {
                content.trashed_items += 1;
                let nodes = state.tree.nodes.values();
                content.trashed_bytes += nodes
                    .filter(|n| n.trash.as_ref().is_some_and(|t| t.root == node.id))
                    .flat_map(|n| versions(state, n.id))
                    .map(|v| v.size)
                    .sum::<u64>();
            }
            if below {
                let due = due_versions(state, node, rule.at);
                content.versions += due.len() as u64;
                content.version_bytes += due.iter().map(|v| v.size).sum::<u64>();
            }
        }
        Ok(content)
    }
}
