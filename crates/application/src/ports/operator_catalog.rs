//! What the operator API and the operator commands read in the catalog (tui-console K12, K13):
//! placement counts and pages, routing-key counts, and the tenant moves. A service port,
//! outside any shard transaction, like [`TenantDirectory`](super::tenant_directory). Read-only:
//! nothing here writes.
//!
//! The production adapter is the Postgres `CatalogAdmin`. Routing keys are only ever counted
//! here, never returned: a key is a token hash, an access key ID or a site slug.

use std::collections::BTreeMap;
use std::fmt;

use async_trait::async_trait;
use rustdrive_domain::shard::{
    MoveMode, MoveStep, Placement, PlacementState, RoutingKeyKind, ShardId, VerifyMode,
};
use rustdrive_domain::{OrgId, TenantId, Timestamp};

use super::page::{Page, PageRequest};
use super::tenant_moves::{MoveId, TenantMove};
use crate::error::AppError;

/// Which placements a page lists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlacementFilter {
    pub shard: Option<ShardId>,
    pub state: Option<PlacementState>,
}

/// Which moves a page lists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MoveListing {
    /// Not yet `done` or `aborted`.
    #[default]
    Unfinished,
    /// `done` or `aborted`.
    Finished,
    All,
}

impl MoveListing {
    pub fn as_str(self) -> &'static str {
        match self {
            MoveListing::Unfinished => "unfinished",
            MoveListing::Finished => "finished",
            MoveListing::All => "all",
        }
    }
}

/// How many live routing keys of each kind a tenant holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RouteCounts {
    pub share_link: u64,
    pub file_request: u64,
    pub access_key: u64,
    pub site_slug: u64,
}

impl RouteCounts {
    /// Adds `n` keys of `kind`.
    pub fn add(&mut self, kind: RoutingKeyKind, n: u64) {
        let slot = match kind {
            RoutingKeyKind::ShareLink => &mut self.share_link,
            RoutingKeyKind::FileRequest => &mut self.file_request,
            RoutingKeyKind::AccessKey => &mut self.access_key,
            RoutingKeyKind::SiteSlug => &mut self.site_slug,
        };
        *slot += n;
    }
}

/// One move as a listing shows it: everything the catalog row holds except the raw
/// verification and replication records and the lease owner (K12).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveSummary {
    pub id: MoveId,
    pub tenant: TenantId,
    /// The tenant's organization; `None` when the catalog no longer places the tenant.
    pub org: Option<OrgId>,
    pub from: ShardId,
    pub to: ShardId,
    pub mode: MoveMode,
    pub verify_mode: VerifyMode,
    pub step: MoveStep,
    pub started_at: Timestamp,
    pub step_started_at: Timestamp,
    pub finished_at: Option<Timestamp>,
    pub fence_attempts: u32,
    pub estimate_seconds: Option<u64>,
    pub abort_requested: bool,
    pub error: Option<String>,
}

#[async_trait]
pub trait OperatorCatalog: Send + Sync + fmt::Debug {
    /// Placements per shard; shards without any are left out.
    async fn tenant_counts(&self) -> Result<BTreeMap<ShardId, u64>, AppError>;

    /// Placements per placement state; states without any are left out.
    async fn placement_counts(&self) -> Result<BTreeMap<PlacementState, u64>, AppError>;

    /// One page of placements matching `filter`, by organization ID (unique, so the order is
    /// total and a page boundary never skips or repeats a tenant).
    async fn placements_page(
        &self,
        filter: &PlacementFilter,
        page: &PageRequest,
    ) -> Result<Page<Placement>, AppError>;

    /// The routing-key counts of each of `tenants` (tenants without keys are left out). Counts
    /// only: the keys themselves are never read.
    async fn route_counts(
        &self,
        tenants: &[TenantId],
    ) -> Result<BTreeMap<TenantId, RouteCounts>, AppError>;

    /// One page of moves, newest first (by start time, then ID).
    async fn moves_page(
        &self,
        listing: MoveListing,
        page: &PageRequest,
    ) -> Result<Page<MoveSummary>, AppError>;

    /// `tenant`'s moves, newest first, at most `limit`.
    async fn moves_of(&self, tenant: TenantId, limit: u16) -> Result<Vec<MoveSummary>, AppError>;

    /// One move with its recorded state. The caller reduces it: the raw verification and
    /// replication records never leave the use case (K12).
    async fn move_by_id(&self, id: MoveId) -> Result<Option<TenantMove>, AppError>;

    /// Unfinished moves by step.
    async fn unfinished_by_step(&self) -> Result<BTreeMap<MoveStep, u64>, AppError>;
}
