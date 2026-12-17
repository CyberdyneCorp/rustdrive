//! What automatic deletion may delete (retention R2, R4 and R17): the trash and the versions the
//! policies make due, over every tenant `active` on the shard. Reached through
//! [`crate::uow::Tx::retention_due`]; used by the `trash.purge` and `versions.prune` singletons
//! and by the preview of a policy change.
//!
//! Every read takes the moment it judges (`at`, the caller's clock). The listings leave out what
//! is preserved ([`Deletion::Automatic`](rustdrive_domain::Deletion)), so preserved items never
//! fill a page, but they only select candidates: the transaction that deletes takes
//! [`crate::ports::RetentionRepo::lock_shared`] and asks again, since a hold may have landed in
//! between.

use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::retention::PolicyScope;
use rustdrive_domain::{NodeId, TenantId, Timestamp, Version};

use crate::error::AppError;

/// A trashed item whose period has passed. The last one of a page is the next page's cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ExpiredTrash {
    pub trashed_at: Timestamp,
    pub tenant: TenantId,
    pub node: NodeId,
}

/// The moment the trash is judged at, and how long it is kept where no policy says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrashRule {
    pub at: Timestamp,
    /// `drive.trash_retention_days`.
    pub installation: Duration,
}

/// A page of a walk over the files with several versions.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PrunableFiles {
    /// Those with a due version.
    pub due: Vec<NodeId>,
    /// Where the next page starts; `None` after the last one.
    pub next: Option<NodeId>,
}

/// What the policies in force make due in a scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DueContent {
    /// Trashed items (an item with everything trashed with it counts once).
    pub trashed_items: u64,
    /// The size of every version in them.
    pub trashed_bytes: u64,
    /// Old versions of files not in the trash.
    pub versions: u64,
    pub version_bytes: u64,
}

#[async_trait]
pub trait RetentionDue: Send {
    /// The database's clock.
    async fn database_time(&mut self) -> Result<Timestamp, AppError>;

    /// Holds not lifted, over the tenants `active` on this shard.
    async fn active_holds(&mut self) -> Result<u64, AppError>;

    /// The nodes a delete in parts left marked purging
    /// ([`crate::ports::TreeRepo::mark_purging`]), whatever their age, after `after`: by tenant
    /// and node, at most `limit`.
    async fn purging_nodes(
        &mut self,
        after: Option<(TenantId, NodeId)>,
        limit: u16,
    ) -> Result<Vec<(TenantId, NodeId)>, AppError>;

    /// The trashed items that have stayed their period, oldest first, after `after`, at most
    /// `limit`. An item follows the policies of its original place; one with a folder inside
    /// that has a trash rule of its own also waits for that folder's period.
    async fn expired_trash(
        &mut self,
        rule: TrashRule,
        after: Option<ExpiredTrash>,
        limit: u16,
    ) -> Result<Vec<ExpiredTrash>, AppError>;

    /// Whether the trashed item `node` has stayed its period; `false` when it is not a trashed
    /// item of its own. Says nothing about whether it is preserved.
    async fn trash_expired(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        rule: TrashRule,
    ) -> Result<bool, AppError>;

    /// The tenants `active` on this shard with a version rule in force at `at`.
    async fn tenants_with_version_rules(
        &mut self,
        at: Timestamp,
    ) -> Result<Vec<TenantId>, AppError>;

    /// Looks at the next `limit` files of `tenant` with several versions, by ID from after
    /// `after`, and returns those with a due version.
    async fn prunable_files(
        &mut self,
        tenant: TenantId,
        at: Timestamp,
        after: Option<NodeId>,
        limit: u16,
    ) -> Result<PrunableFiles, AppError>;

    /// The due versions of `file`, oldest first, at most `limit`: past every version rule the
    /// file follows, and neither current, kept forever nor preserved. None for a trashed or
    /// quarantined file.
    async fn due_versions(
        &mut self,
        tenant: TenantId,
        file: NodeId,
        at: Timestamp,
        limit: u16,
    ) -> Result<Vec<Version>, AppError>;

    /// What is due in `scope` by the policies this transaction sees. Preserved content counts
    /// too: who reads the figures may not know of a hold (R6).
    async fn due_content(
        &mut self,
        tenant: TenantId,
        scope: PolicyScope,
        rule: TrashRule,
    ) -> Result<DueContent, AppError>;
}
