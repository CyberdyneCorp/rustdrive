//! Retention policies, the deletion lock and the coverage checks (`tenant_retention`,
//! `retention_policies` and the functions of migration 1401; retention R2 to R5). Reached
//! through [`crate::uow::Tx::retention`].
//!
//! **The deletion lock.** A transaction that deletes or shreds content, or moves a node to
//! another parent, calls [`RetentionRepo::lock_shared`] before it reads or locks anything else
//! of the tree, then asks [`RetentionRepo::is_preserved`]. Placing or lifting a hold locks the
//! same row exclusively ([`crate::ports::LegalHoldRepo`] does it itself), so a hold waits for
//! deletions in flight and every later one sees it. In `PostgreSQL` triggers repeat the check; a
//! deletion they refuse fails with `retained`.

use async_trait::async_trait;
use rustdrive_domain::retention::{PolicyRevision, PolicyRules, PolicyScope, ScopedRules};
use rustdrive_domain::{
    BlobId, Deletion, NodeId, PolicyId, SubjectId, TenantId, Timestamp, VersionId,
};

use crate::error::AppError;

/// A tenant's `tenant_retention` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TenantRetention {
    /// Holds not lifted.
    pub active_holds: u64,
    /// Content of the tenant is, or was, under a minimum retention (release 2).
    pub has_retention: bool,
}

impl TenantRetention {
    /// Whether a requested deletion must be checked at all. An automatic one is always checked:
    /// a hold lifted less than 7 days ago still counts for it.
    pub fn in_use(&self) -> bool {
        self.active_holds > 0 || self.has_retention
    }
}

/// What a deletion would remove or make unreadable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeletionScope<'a> {
    /// A node with everything below it.
    Subtree(NodeId),
    /// Versions of files that stay.
    Versions(&'a [VersionId]),
    /// A blob, through its key: every version that uses it.
    Blob(BlobId),
    /// Everything of the tenant, through its keys.
    Tenant,
}

/// A policy revision about to be stored; the repository numbers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPolicyRevision {
    pub id: PolicyId,
    pub tenant: TenantId,
    pub scope: PolicyScope,
    /// Empty rules remove the scope's policy.
    pub rules: PolicyRules,
    /// When the rules apply: `created_at`, or later for a shortening.
    pub effective_at: Timestamp,
    pub created_by: SubjectId,
    pub created_at: Timestamp,
}

/// A scope's policy at a moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopePolicy {
    pub scope: PolicyScope,
    /// The revision that applies. Its rules are empty once the policy was removed.
    pub in_force: Option<PolicyRevision>,
    /// The revision waiting for its time; until then it can be cancelled.
    pub pending: Option<PolicyRevision>,
}

#[async_trait]
pub trait RetentionRepo: Send {
    /// The tenant's row, shared-locked until the transaction ends (created when missing): what
    /// deletions, shreds and moves take first (see the module documentation).
    async fn lock_shared(&mut self, tenant: TenantId) -> Result<TenantRetention, AppError>;

    /// The tenant's row, locked exclusively until the transaction ends (created when missing):
    /// what changes of holds take. Waits for every [`Self::lock_shared`] holder.
    async fn lock_exclusive(&mut self, tenant: TenantId) -> Result<TenantRetention, AppError>;

    /// Whether a hold (or, from release 2, a minimum retention) keeps anything in `scope` from
    /// `deletion`. A quarantined upload is never preserved. A node, version or blob that does not
    /// exist is not preserved.
    async fn is_preserved(
        &mut self,
        tenant: TenantId,
        scope: DeletionScope<'_>,
        deletion: Deletion,
    ) -> Result<bool, AppError>;

    /// The nodes among `nodes` whose subtree [`Self::is_preserved`], in one query: what emptying
    /// the trash skips.
    async fn preserved_among(
        &mut self,
        tenant: TenantId,
        nodes: &[NodeId],
        deletion: Deletion,
    ) -> Result<Vec<NodeId>, AppError>;

    /// Stores the scope's next revision and returns it. A revision of the scope still waiting
    /// for its time is cancelled: the new one replaces it. `not_found` when the folder does not
    /// exist in the tenant, `conflict` when a concurrent change took the number.
    async fn add_policy(&mut self, new: &NewPolicyRevision) -> Result<PolicyRevision, AppError>;

    /// Cancels the scope's revision that waits for a time after `at`, and returns it; `None`
    /// when none does.
    async fn cancel_pending_policy(
        &mut self,
        tenant: TenantId,
        scope: PolicyScope,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<Option<PolicyRevision>, AppError>;

    /// The scope's policy at `at`; both parts `None` when it never had one.
    async fn policy(
        &mut self,
        tenant: TenantId,
        scope: PolicyScope,
        at: Timestamp,
    ) -> Result<ScopePolicy, AppError>;

    /// Every scope's policy at `at`: the tenant's first, then the folders' by ID. A removed one
    /// is listed, with empty rules in force.
    async fn policies(
        &mut self,
        tenant: TenantId,
        at: Timestamp,
    ) -> Result<Vec<ScopePolicy>, AppError>;

    /// The rules in force at `at` on the way from `node` (itself included) up to the tenant,
    /// nearest first: the chain [`rustdrive_domain::retention::EffectivePolicy::resolve`]
    /// resolves. A trashed node keeps its place, so this is its original one.
    async fn policy_chain(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        at: Timestamp,
    ) -> Result<Vec<ScopedRules>, AppError>;

    /// The way up of each folder in `folders`: the folder, then its ancestors up to its drive's
    /// root. One that does not exist is left out; the order is not `folders`'.
    async fn ways_up(
        &mut self,
        tenant: TenantId,
        folders: &[NodeId],
    ) -> Result<Vec<Vec<NodeId>>, AppError>;
}
