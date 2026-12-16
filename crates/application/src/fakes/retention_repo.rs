//! `RetentionRepo` and `LegalHoldRepo` over the fake state, with the rules of migrations 1400
//! and 1401: coverage from a node's place and a version's creator, the release grace, the
//! revisions of a policy. The fake tree does not refuse to delete preserved content as the
//! database's triggers do, so a use case that forgets to ask is visible in a test.

use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::retention::{PolicyRevision, PolicyScope, ScopedRules};
use rustdrive_domain::{
    BlobId, Deletion, DriveKind, HeldTarget, HoldId, HoldRelease, HoldTarget, LegalHold, Node,
    NodeId, NodeKind, SubjectId, TenantId, Timestamp, Version,
};

use super::{FakeState, FakeTx, paginate};
use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};
use crate::ports::{
    DeletionScope, Departure, HoldSummary, LegalHoldRepo, NewPolicyRevision, RetentionRepo,
    ScopePolicy, TenantRetention,
};

/// A stored revision and whether it was cancelled before it took effect.
#[derive(Debug, Clone)]
pub struct StoredRevision {
    pub revision: PolicyRevision,
    pub cancelled: bool,
}

#[derive(Debug, Clone, Default)]
pub struct RetentionTable {
    pub policies: Vec<StoredRevision>,
    pub holds: BTreeMap<(TenantId, HoldId), LegalHold>,
    /// In the order they were added.
    pub targets: Vec<(TenantId, HoldId, HeldTarget)>,
    /// Tenants with `has_retention`.
    pub retained: std::collections::BTreeSet<TenantId>,
    /// How far the fake database's clock is ahead of the world's, for the clock guard.
    pub database_ahead: time::Duration,
}

impl RetentionTable {
    fn summary(&self, hold: &LegalHold) -> HoldSummary {
        let count = |derived: bool| {
            self.targets
                .iter()
                .filter(|(t, h, target)| {
                    (*t, *h) == (hold.tenant, hold.id) && target.derived == derived
                })
                .count() as u64
        };
        HoldSummary {
            hold: hold.clone(),
            targets: count(false),
            derived: count(true),
        }
    }

    fn row(&self, tenant: TenantId) -> TenantRetention {
        let active = |h: &&LegalHold| h.tenant == tenant && h.is_active();
        TenantRetention {
            active_holds: self.holds.values().filter(active).count() as u64,
            has_retention: self.retained.contains(&tenant),
        }
    }

    /// The revisions of `scope` not cancelled, oldest first.
    fn revisions(
        &self,
        tenant: TenantId,
        scope: PolicyScope,
    ) -> impl DoubleEndedIterator<Item = &PolicyRevision> {
        self.policies
            .iter()
            .filter(|p| !p.cancelled)
            .map(|p| &p.revision)
            .filter(move |r| r.tenant == tenant && r.scope == scope)
    }

    pub(super) fn policy(
        &self,
        tenant: TenantId,
        scope: PolicyScope,
        at: Timestamp,
    ) -> ScopePolicy {
        let latest = |pending: bool| {
            self.revisions(tenant, scope)
                .rfind(|r| (r.effective_at > at) == pending)
                .cloned()
        };
        ScopePolicy {
            scope,
            in_force: latest(false),
            pending: latest(true),
        }
    }

    /// Cancels the revision of `scope` waiting for a time after `at`.
    fn cancel_pending(
        &mut self,
        tenant: TenantId,
        scope: PolicyScope,
        at: Timestamp,
    ) -> Option<PolicyRevision> {
        let pending = self.policies.iter_mut().find(|p| {
            let r = &p.revision;
            !p.cancelled && r.tenant == tenant && r.scope == scope && r.effective_at > at
        })?;
        pending.cancelled = true;
        Some(pending.revision.clone())
    }
}

/// One coverage question over the fake state.
pub(super) struct Coverage<'a> {
    state: &'a FakeState,
    tenant: TenantId,
    deletion: Deletion,
    now: Timestamp,
}

impl Coverage<'_> {
    /// The targets of the holds that count.
    fn targets(&self) -> impl Iterator<Item = (HoldId, &HoldTarget)> {
        let table = &self.state.retention;
        table
            .targets
            .iter()
            .filter(|(tenant, hold, _)| {
                *tenant == self.tenant
                    && table
                        .holds
                        .get(&(*tenant, *hold))
                        .is_some_and(|h| h.stops(self.deletion, self.now))
            })
            .map(|(_, hold, held)| (*hold, &held.target))
    }

    fn node(&self, id: NodeId) -> Option<&Node> {
        self.state.tree.find(self.tenant, id)
    }

    fn versions(&self) -> impl Iterator<Item = &Version> {
        let versions = self.state.versions.versions.values();
        versions.filter(|v| v.tenant == self.tenant)
    }

    fn creator_held(&self, creator: &SubjectId) -> bool {
        self.targets().any(|(_, t)| t.user() == Some(creator))
    }

    /// The node is on or below a held node, or in a held user's personal drive.
    fn place_held(&self, node: &Node) -> bool {
        let place = lineage(self.state, self.tenant, node.id);
        let owner = self.state.drives.drives.get(&node.drive).map(|d| &d.kind);
        self.targets().any(|(_, target)| {
            target.node().is_some_and(|n| place.contains(&n))
                || matches!(owner, Some(DriveKind::Personal { owner })
                    if target.user() == Some(owner))
        })
    }

    /// One node with its versions.
    fn node_preserved(&self, node: &Node) -> bool {
        if self.state.tree.quarantined.contains(&node.id) {
            return false;
        }
        self.place_held(node)
            || self
                .versions()
                .any(|v| v.node == node.id && self.creator_held(&v.created_by))
    }

    pub(super) fn subtree_preserved(&self, top: NodeId) -> bool {
        self.state
            .tree
            .nodes
            .values()
            .filter(|n| n.tenant == self.tenant)
            .filter(|n| lineage(self.state, self.tenant, n.id).contains(&top))
            .any(|n| self.node_preserved(n))
    }

    pub(super) fn version_preserved(&self, version: &Version) -> bool {
        self.node(version.node).is_some_and(|node| {
            !self.state.tree.quarantined.contains(&node.id)
                && (self.creator_held(&version.created_by) || self.place_held(node))
        })
    }

    fn blob_preserved(&self, blob: BlobId) -> bool {
        self.versions()
            .any(|v| v.blob == blob && self.version_preserved(v))
    }

    fn tenant_preserved(&self) -> bool {
        let table = &self.state.retention;
        let holds = table.holds.values().filter(|h| h.tenant == self.tenant);
        table.retained.contains(&self.tenant)
            || holds.into_iter().any(|h| h.stops(self.deletion, self.now))
    }
}

/// `id` and the folders above it, nearest first; empty when it does not exist.
pub(super) fn lineage(state: &FakeState, tenant: TenantId, id: NodeId) -> Vec<NodeId> {
    let mut place = Vec::new();
    let mut next = Some(id);
    while let Some(node) = next.and_then(|id| state.tree.find(tenant, id)) {
        place.push(node.id);
        next = node.parent;
    }
    place
}

impl FakeTx {
    pub(super) fn coverage(&mut self, tenant: TenantId, deletion: Deletion) -> Coverage<'_> {
        let now = self.now();
        Coverage {
            state: self.state(),
            tenant,
            deletion,
            now,
        }
    }
}

#[async_trait]
impl RetentionRepo for FakeTx {
    async fn lock_shared(&mut self, tenant: TenantId) -> Result<TenantRetention, AppError> {
        Ok(self.state().retention.row(tenant))
    }

    async fn lock_exclusive(&mut self, tenant: TenantId) -> Result<TenantRetention, AppError> {
        Ok(self.state().retention.row(tenant))
    }

    async fn is_preserved(
        &mut self,
        tenant: TenantId,
        scope: DeletionScope<'_>,
        deletion: Deletion,
    ) -> Result<bool, AppError> {
        let coverage = self.coverage(tenant, deletion);
        Ok(match scope {
            DeletionScope::Subtree(top) => coverage.subtree_preserved(top),
            DeletionScope::Versions(ids) => coverage
                .versions()
                .any(|v| ids.contains(&v.id) && coverage.version_preserved(v)),
            DeletionScope::Blob(blob) => coverage.blob_preserved(blob),
            DeletionScope::Tenant => coverage.tenant_preserved(),
        })
    }

    async fn preserved_among(
        &mut self,
        tenant: TenantId,
        nodes: &[NodeId],
        deletion: Deletion,
    ) -> Result<Vec<NodeId>, AppError> {
        let coverage = self.coverage(tenant, deletion);
        let preserved = nodes.iter().filter(|id| coverage.subtree_preserved(**id));
        Ok(preserved.copied().collect())
    }

    async fn add_policy(&mut self, new: &NewPolicyRevision) -> Result<PolicyRevision, AppError> {
        let state = self.state();
        if let PolicyScope::Folder(node) = new.scope
            && state.tree.find(new.tenant, node).is_none()
        {
            return Err(AppError::not_found());
        }
        let table = &mut state.retention;
        table.cancel_pending(new.tenant, new.scope, new.created_at);
        let last = table
            .policies
            .iter()
            .filter(|p| p.revision.tenant == new.tenant && p.revision.scope == new.scope)
            .map(|p| p.revision.revision)
            .max();
        let revision = PolicyRevision {
            id: new.id,
            tenant: new.tenant,
            scope: new.scope,
            revision: last.unwrap_or(0) + 1,
            rules: new.rules,
            effective_at: new.effective_at,
            created_by: new.created_by.clone(),
            created_at: new.created_at,
        };
        table.policies.push(StoredRevision {
            revision: revision.clone(),
            cancelled: false,
        });
        Ok(revision)
    }

    async fn cancel_pending_policy(
        &mut self,
        tenant: TenantId,
        scope: PolicyScope,
        _by: &SubjectId,
        at: Timestamp,
    ) -> Result<Option<PolicyRevision>, AppError> {
        Ok(self.state().retention.cancel_pending(tenant, scope, at))
    }

    async fn policy(
        &mut self,
        tenant: TenantId,
        scope: PolicyScope,
        at: Timestamp,
    ) -> Result<ScopePolicy, AppError> {
        Ok(self.state().retention.policy(tenant, scope, at))
    }

    async fn policies(
        &mut self,
        tenant: TenantId,
        at: Timestamp,
    ) -> Result<Vec<ScopePolicy>, AppError> {
        let state = self.state();
        let table = &state.retention;
        // A deleted folder's policy goes with it (ON DELETE CASCADE).
        let scopes: std::collections::BTreeSet<PolicyScope> = table
            .policies
            .iter()
            .filter(|p| !p.cancelled && p.revision.tenant == tenant)
            .map(|p| p.revision.scope)
            .filter(|s| {
                s.folder()
                    .is_none_or(|node| state.tree.find(tenant, node).is_some())
            })
            .collect();
        Ok(scopes
            .into_iter()
            .map(|scope| table.policy(tenant, scope, at))
            .collect())
    }

    async fn policy_chain(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        at: Timestamp,
    ) -> Result<Vec<ScopedRules>, AppError> {
        let state = self.state();
        let place = lineage(state, tenant, node);
        let scopes = place.into_iter().map(PolicyScope::Folder);
        Ok(scopes
            .chain([PolicyScope::Tenant])
            .filter_map(|scope| {
                let in_force = state.retention.policy(tenant, scope, at).in_force?;
                let rules = in_force.rules;
                (!rules.is_empty()).then_some(ScopedRules { scope, rules })
            })
            .collect())
    }

    async fn ways_up(
        &mut self,
        tenant: TenantId,
        folders: &[NodeId],
    ) -> Result<Vec<Vec<NodeId>>, AppError> {
        let state = self.state();
        let ways = folders.iter().map(|f| lineage(state, tenant, *f));
        Ok(ways.filter(|way| !way.is_empty()).collect())
    }
}

#[async_trait]
impl LegalHoldRepo for FakeTx {
    async fn insert(&mut self, hold: &LegalHold) -> Result<(), AppError> {
        let holds = &mut self.state().retention.holds;
        let key = (hold.tenant, hold.id);
        if holds.contains_key(&key) {
            return Err(AppError::conflict("a legal hold with this ID exists"));
        }
        let active = LegalHold {
            release: None,
            ..hold.clone()
        };
        holds.insert(key, active);
        Ok(())
    }

    async fn get(&mut self, tenant: TenantId, id: HoldId) -> Result<Option<HoldSummary>, AppError> {
        let table = &self.state().retention;
        Ok(table.holds.get(&(tenant, id)).map(|h| table.summary(h)))
    }

    async fn list(
        &mut self,
        tenant: TenantId,
        active_only: bool,
        page: &PageRequest,
    ) -> Result<Page<HoldSummary>, AppError> {
        let table = &self.state().retention;
        let mut holds: Vec<&LegalHold> = table
            .holds
            .values()
            .filter(|h| h.tenant == tenant && (h.is_active() || !active_only))
            .collect();
        holds.sort_by_key(|h| std::cmp::Reverse((h.placed_at, h.id)));
        let summaries = holds.into_iter().map(|h| table.summary(h)).collect();
        Ok(paginate(summaries, page))
    }

    async fn add_targets(
        &mut self,
        tenant: TenantId,
        id: HoldId,
        targets: &[HoldTarget],
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<Vec<HoldTarget>, AppError> {
        let table = &mut self.state().retention;
        let hold = table.holds.get(&(tenant, id));
        if !hold.ok_or_else(AppError::not_found)?.is_active() {
            return Err(lifted());
        }
        let mut added = Vec::new();
        for target in targets {
            let there = table.targets.iter().any(|(t, h, row)| {
                (*t, *h) == (tenant, id)
                    && (row.target.node(), row.target.user()) == (target.node(), target.user())
            });
            if there {
                continue;
            }
            let row = HeldTarget {
                target: target.clone(),
                derived: false,
                added_by: Some(by.clone()),
                added_at: at,
            };
            table.targets.push((tenant, id, row));
            added.push(target.clone());
        }
        Ok(added)
    }

    async fn targets(
        &mut self,
        tenant: TenantId,
        id: HoldId,
        page: &PageRequest,
    ) -> Result<Page<HeldTarget>, AppError> {
        let targets = self.state().retention.targets.iter();
        let mut held: Vec<HeldTarget> = targets
            .filter(|(t, h, _)| (*t, *h) == (tenant, id))
            .map(|(_, _, held)| held.clone())
            .collect();
        held.sort_by_key(|h| h.added_at);
        Ok(paginate(held, page))
    }

    async fn release(
        &mut self,
        tenant: TenantId,
        id: HoldId,
        by: &SubjectId,
        reason: &str,
    ) -> Result<Option<LegalHold>, AppError> {
        let at = self.now();
        let holds = &mut self.state().retention.holds;
        let Some(hold) = holds.get_mut(&(tenant, id)).filter(|h| h.is_active()) else {
            return Ok(None);
        };
        hold.release = Some(HoldRelease {
            by: by.clone(),
            at,
            reason: reason.to_owned(),
        });
        Ok(Some(hold.clone()))
    }

    async fn follow_move(&mut self, departure: Departure<'_>) -> Result<Vec<HoldId>, AppError> {
        let tenant = departure.tenant;
        let coverage = self.coverage(tenant, Deletion::Automatic);
        let Some(node) = coverage.node(departure.node) else {
            return Ok(Vec::new());
        };
        let target = match node.kind {
            NodeKind::Folder => HoldTarget::Folder(node.id),
            NodeKind::File | NodeKind::Shortcut { .. } => HoldTarget::File(node.id),
        };
        let left = lineage(coverage.state, tenant, departure.node);
        let entered = lineage(coverage.state, tenant, departure.new_parent);
        let on = |place: &[NodeId]| -> std::collections::BTreeSet<HoldId> {
            coverage
                .targets()
                .filter(|(_, t)| t.node().is_some_and(|n| place.contains(&n)))
                .map(|(hold, _)| hold)
                .collect()
        };
        let named = on(&left[..1]);
        let (above, stays) = (on(&left[1..]), on(&entered));
        let gained: Vec<HoldId> = above
            .into_iter()
            .filter(|h| !named.contains(h) && !stays.contains(h))
            .collect();
        for hold in &gained {
            let held = HeldTarget {
                target: target.clone(),
                derived: true,
                added_by: departure.by.cloned(),
                added_at: departure.at,
            };
            self.state().retention.targets.push((tenant, *hold, held));
        }
        Ok(gained)
    }

    async fn partly_deleted(
        &mut self,
        tenant: TenantId,
        nodes: &[NodeId],
    ) -> Result<Vec<NodeId>, AppError> {
        let state = self.state();
        let purging = &state.tree.purging;
        let partly = |id: &&NodeId| {
            let Some(node) = state.tree.find(tenant, **id) else {
                return false;
            };
            let place = lineage(state, tenant, node.id);
            let above = if node.is_folder() { place.len() } else { 1 };
            place[..above].iter().any(|n| purging.contains(n))
                || purging
                    .iter()
                    .any(|below| lineage(state, tenant, *below).contains(&node.id))
        };
        Ok(nodes.iter().filter(partly).copied().collect())
    }
}

fn lifted() -> AppError {
    AppError::conflict("the legal hold is lifted")
}
