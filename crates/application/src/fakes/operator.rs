//! Fakes of the operator ports (tui-console K13): [`FakeOperatorCatalog`] and
//! [`FakeShardReports`].

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use rustdrive_domain::shard::{MoveStep, Placement, PlacementState, RouteKey, ShardId};
use rustdrive_domain::{OrgId, TenantId};
use time::Date;

use crate::error::AppError;
use crate::ports::operator_catalog::{
    MoveListing, MoveSummary, OperatorCatalog, PlacementFilter, RouteCounts,
};
use crate::ports::page::{Page, PageCursor, PageRequest};
use crate::ports::shard_reports::ShardReports;
use crate::ports::tenant_moves::{MoveId, TenantMove};
use crate::tenancy::reports::{AuditState, JobBacklog, TenantUsage, UsageSnapshotRow};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, Default)]
struct Catalog {
    placements: BTreeMap<OrgId, Placement>,
    routes: Vec<RouteKey>,
    moves: Vec<TenantMove>,
}

/// The catalog's operator reads in memory. `set_unavailable(true)` fails every call with 503,
/// like a catalog outage.
#[derive(Debug, Default)]
pub struct FakeOperatorCatalog {
    catalog: Mutex<Catalog>,
    unavailable: AtomicBool,
}

impl FakeOperatorCatalog {
    pub fn put_placement(&self, placement: Placement) {
        lock(&self.catalog)
            .placements
            .insert(placement.org.clone(), placement);
    }

    pub fn put_route(&self, route: RouteKey) {
        lock(&self.catalog).routes.push(route);
    }

    /// Stores (or replaces) a move.
    pub fn put_move(&self, m: TenantMove) {
        let mut catalog = lock(&self.catalog);
        catalog.moves.retain(|old| old.id != m.id);
        catalog.moves.push(m);
    }

    pub fn set_unavailable(&self, unavailable: bool) {
        self.unavailable.store(unavailable, Ordering::SeqCst);
    }

    fn up(&self) -> Result<MutexGuard<'_, Catalog>, AppError> {
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(AppError::unavailable("the catalog is unavailable"));
        }
        Ok(lock(&self.catalog))
    }
}

impl Catalog {
    fn org_of(&self, tenant: TenantId) -> Option<OrgId> {
        self.placements
            .values()
            .find(|p| p.tenant == tenant)
            .map(|p| p.org.clone())
    }

    fn summary(&self, m: &TenantMove) -> MoveSummary {
        MoveSummary {
            id: m.id,
            tenant: m.tenant,
            org: self.org_of(m.tenant),
            from: m.from.clone(),
            to: m.to.clone(),
            mode: m.mode,
            verify_mode: m.verify_mode,
            step: m.step,
            started_at: m.started_at,
            step_started_at: m.step_started_at,
            finished_at: m.finished_at,
            fence_attempts: m.fence_attempts,
            estimate_seconds: m.estimate_seconds,
            abort_requested: m.abort_requested,
            error: m.error.clone(),
        }
    }

    /// Moves newest first (start time, then ID).
    fn newest_first(&self) -> Vec<&TenantMove> {
        let mut moves: Vec<&TenantMove> = self.moves.iter().collect();
        moves.sort_by_key(|m| std::cmp::Reverse((m.started_at, m.id)));
        moves
    }
}

/// `items` after the offset `page` names, at most `page.limit`, with the next offset.
fn page_of<T>(items: Vec<T>, page: &PageRequest) -> Page<T> {
    let start: usize = page
        .after
        .as_ref()
        .and_then(|c| c.0.parse().ok())
        .unwrap_or(0);
    let end = start + page.limit_usize();
    let next = (items.len() > end).then(|| PageCursor(end.to_string()));
    let items = items
        .into_iter()
        .skip(start)
        .take(page.limit_usize())
        .collect();
    Page { items, next }
}

fn listed(listing: MoveListing, step: MoveStep) -> bool {
    match listing {
        MoveListing::Unfinished => !step.is_finished(),
        MoveListing::Finished => step.is_finished(),
        MoveListing::All => true,
    }
}

#[async_trait]
impl OperatorCatalog for FakeOperatorCatalog {
    async fn tenant_counts(&self) -> Result<BTreeMap<ShardId, u64>, AppError> {
        let mut counts = BTreeMap::new();
        for p in self.up()?.placements.values() {
            *counts.entry(p.shard.clone()).or_insert(0) += 1;
        }
        Ok(counts)
    }

    async fn placement_counts(&self) -> Result<BTreeMap<PlacementState, u64>, AppError> {
        let mut counts = BTreeMap::new();
        for p in self.up()?.placements.values() {
            *counts.entry(p.state).or_insert(0) += 1;
        }
        Ok(counts)
    }

    async fn placements_page(
        &self,
        filter: &PlacementFilter,
        page: &PageRequest,
    ) -> Result<Page<Placement>, AppError> {
        let matching: Vec<Placement> = self
            .up()?
            .placements
            .values()
            .filter(|p| filter.shard.as_ref().is_none_or(|s| &p.shard == s))
            .filter(|p| filter.state.is_none_or(|s| p.state == s))
            .cloned()
            .collect();
        Ok(page_of(matching, page))
    }

    async fn route_counts(
        &self,
        tenants: &[TenantId],
    ) -> Result<BTreeMap<TenantId, RouteCounts>, AppError> {
        let mut counts: BTreeMap<TenantId, RouteCounts> = BTreeMap::new();
        for route in self
            .up()?
            .routes
            .iter()
            .filter(|r| tenants.contains(&r.tenant))
        {
            counts.entry(route.tenant).or_default().add(route.kind, 1);
        }
        Ok(counts)
    }

    async fn moves_page(
        &self,
        listing: MoveListing,
        page: &PageRequest,
    ) -> Result<Page<MoveSummary>, AppError> {
        let catalog = self.up()?;
        let moves: Vec<MoveSummary> = catalog
            .newest_first()
            .into_iter()
            .filter(|m| listed(listing, m.step))
            .map(|m| catalog.summary(m))
            .collect();
        Ok(page_of(moves, page))
    }

    async fn moves_of(&self, tenant: TenantId, limit: u16) -> Result<Vec<MoveSummary>, AppError> {
        let catalog = self.up()?;
        Ok(catalog
            .newest_first()
            .into_iter()
            .filter(|m| m.tenant == tenant)
            .take(usize::from(limit))
            .map(|m| catalog.summary(m))
            .collect())
    }

    async fn move_by_id(&self, id: MoveId) -> Result<Option<TenantMove>, AppError> {
        Ok(self.up()?.moves.iter().find(|m| m.id == id).cloned())
    }

    async fn unfinished_by_step(&self) -> Result<BTreeMap<MoveStep, u64>, AppError> {
        let mut counts = BTreeMap::new();
        for m in self.up()?.moves.iter().filter(|m| !m.step.is_finished()) {
            *counts.entry(m.step).or_insert(0) += 1;
        }
        Ok(counts)
    }
}

/// How a [`FakeShardReports`] answers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ShardMode {
    #[default]
    Answer,
    /// Every report fails with 503.
    Fail,
    /// Every report waits forever (the fan-out's timeout ends it).
    Hang,
}

#[derive(Debug, Default)]
struct Rows {
    usage: Vec<TenantUsage>,
    snapshots: Vec<UsageSnapshotRow>,
    jobs: Vec<JobBacklog>,
    audit: Vec<AuditState>,
    mode: ShardMode,
}

/// One shard's report rows in memory, counting the reports asked of it.
#[derive(Debug, Default)]
pub struct FakeShardReports {
    rows: Mutex<Rows>,
    calls: AtomicUsize,
}

impl FakeShardReports {
    pub fn put_usage(&self, row: TenantUsage) {
        lock(&self.rows).usage.push(row);
    }

    pub fn put_snapshot(&self, row: UsageSnapshotRow) {
        lock(&self.rows).snapshots.push(row);
    }

    pub fn put_jobs(&self, row: JobBacklog) {
        lock(&self.rows).jobs.push(row);
    }

    pub fn put_audit(&self, row: AuditState) {
        lock(&self.rows).audit.push(row);
    }

    pub fn set_mode(&self, mode: ShardMode) {
        lock(&self.rows).mode = mode;
    }

    /// How many reports were asked of this shard.
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    async fn answer<T: Clone>(
        &self,
        pick: impl FnOnce(&Rows) -> Vec<T>,
    ) -> Result<Vec<T>, AppError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let (mode, rows) = {
            let rows = lock(&self.rows);
            (rows.mode, pick(&rows))
        };
        match mode {
            ShardMode::Answer => Ok(rows),
            ShardMode::Fail => Err(AppError::unavailable("the database is unavailable")),
            ShardMode::Hang => std::future::pending().await,
        }
    }
}

#[async_trait]
impl ShardReports for FakeShardReports {
    async fn usage(&self) -> Result<Vec<TenantUsage>, AppError> {
        self.answer(|r| r.usage.clone()).await
    }

    async fn usage_of(&self, tenants: &[TenantId]) -> Result<Vec<TenantUsage>, AppError> {
        self.answer(|r| {
            r.usage
                .iter()
                .filter(|u| tenants.contains(&u.tenant))
                .cloned()
                .collect()
        })
        .await
    }

    async fn job_backlog(&self) -> Result<Vec<JobBacklog>, AppError> {
        self.answer(|r| r.jobs.clone()).await
    }

    async fn audit_states(&self) -> Result<Vec<AuditState>, AppError> {
        self.answer(|r| r.audit.clone()).await
    }

    async fn audit_states_of(&self, tenants: &[TenantId]) -> Result<Vec<AuditState>, AppError> {
        self.answer(|r| {
            r.audit
                .iter()
                .filter(|a| tenants.contains(&a.tenant))
                .cloned()
                .collect()
        })
        .await
    }

    async fn usage_snapshots_of(
        &self,
        tenants: &[TenantId],
        from: Date,
        to: Date,
    ) -> Result<Vec<UsageSnapshotRow>, AppError> {
        let mut rows = self
            .answer(|r| {
                r.snapshots
                    .iter()
                    .filter(|s| tenants.contains(&s.tenant) && (from..=to).contains(&s.day))
                    .cloned()
                    .collect()
            })
            .await?;
        rows.sort_by(|a, b| (&a.org, a.day).cmp(&(&b.org, b.day)));
        Ok(rows)
    }
}
