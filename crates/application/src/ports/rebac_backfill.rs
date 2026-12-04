//! What the one-off `rebac_backfill` job reads and records (decision B3). Reached through
//! [`crate::uow::Tx::rebac_backfill`].
//!
//! The job writes the graph relationships of data that predates phase 2 (drive roles and every
//! node's `parent`) by enqueueing them in the relationship outbox, one page per transaction,
//! together with the page's progress row. A killed run therefore resumes after its last
//! committed page, and nothing is enqueued twice.
//!
//! The page reads lock their rows for share, so a concurrent move or membership change (which
//! locks the same rows for update) commits either before the page reads it or after the page
//! committed; its own outbox entry then comes after the backfill's.

use async_trait::async_trait;
use rustdrive_domain::{Drive, DriveId, NodeId, TenantId};
use uuid::Uuid;

use crate::error::AppError;

/// The passes of the backfill, run in this order for each tenant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BackfillStep {
    /// Drive organizers and members (with the members' `editor` grant on the root folder).
    Drives,
    /// The `parent` relationship of every node.
    Nodes,
}

impl BackfillStep {
    pub const ALL: [BackfillStep; 2] = [BackfillStep::Drives, BackfillStep::Nodes];

    /// Database name (`rebac_backfill_progress.step`).
    pub fn as_str(self) -> &'static str {
        match self {
            BackfillStep::Drives => "drives",
            BackfillStep::Nodes => "nodes",
        }
    }
}

/// How far one step of one tenant got.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BackfillProgress {
    /// The last drive or node ID handled; `None` before the first page.
    pub after: Option<Uuid>,
    pub done: bool,
}

/// A node as the backfill needs it: where it hangs in the graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeLink {
    pub tenant: TenantId,
    pub id: NodeId,
    pub drive: DriveId,
    /// `None` for a drive root, whose parent in the graph is the drive.
    pub parent: Option<NodeId>,
    /// Folders are `folder` objects; files and shortcuts are `file` objects.
    pub folder: bool,
}

#[async_trait]
pub trait RebacBackfillRepo: Send {
    /// Up to `limit` tenants, in ID order, whose `step` is not done (cross-tenant work list).
    async fn tenants_pending(
        &mut self,
        step: BackfillStep,
        limit: u16,
    ) -> Result<Vec<TenantId>, AppError>;

    /// The tenant's progress on `step`; the default before the first page.
    async fn progress(
        &mut self,
        tenant: TenantId,
        step: BackfillStep,
    ) -> Result<BackfillProgress, AppError>;

    async fn save_progress(
        &mut self,
        tenant: TenantId,
        step: BackfillStep,
        progress: BackfillProgress,
    ) -> Result<(), AppError>;

    /// Up to `limit` drives of the tenant with an ID above `after`, in ID order, locked for
    /// share until the transaction ends.
    async fn drives_after(
        &mut self,
        tenant: TenantId,
        after: Option<DriveId>,
        limit: u16,
    ) -> Result<Vec<Drive>, AppError>;

    /// Up to `limit` nodes of the tenant (trashed ones too) with an ID above `after`, in ID
    /// order, locked for share until the transaction ends.
    async fn nodes_after(
        &mut self,
        tenant: TenantId,
        after: Option<NodeId>,
        limit: u16,
    ) -> Result<Vec<NodeLink>, AppError>;
}
