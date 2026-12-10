//! The one-off `rebac_backfill` singleton (decision B3, design D-2.2): writes the graph
//! relationships of data created before phase 2, so existing drives keep their phase-1 access.
//!
//! For each tenant, two steps, page by page in ID order:
//!
//! 1. **Drives**: the organizer of every drive (a personal drive's owner, a shared drive's
//!    organizers) and every shared-drive member as `drive#member` plus an `editor` grant on
//!    the drive's root folder, so phase-1 members keep write access.
//! 2. **Nodes**: the `parent` of every node, trashed ones included.
//!
//! Each page is one transaction: it enqueues the page's relationships in the outbox and saves
//! the step's progress, so a killed run resumes after its last committed page and enqueues
//! nothing twice. The relay delivers the entries. Writing a relationship that exists already
//! succeeds, so the overlap with what the request path wrote since the upgrade is harmless. A
//! finished tenant is skipped; a tenant created later is walked once.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{Drive, DriveId, DriveKind, NodeId, RelationshipOp, TenantId};

use super::tuples::{drive_role, enqueue, parent_of_link, writes};
use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::page::PageRequest;
use crate::ports::singleton_lock::SingletonGuard;
use crate::ports::{BackfillProgress, BackfillStep};
use crate::uow::{Tx, UnitOfWork};

/// Writes the relationships of phase-1 data through the outbox.
#[derive(Debug)]
pub struct RebacBackfill {
    uow: Arc<dyn UnitOfWork>,
    page: u16,
}

/// Members read per page of one drive.
const MEMBER_PAGE: u16 = 500;

impl RebacBackfill {
    /// The singleton's lock name.
    pub const NAME: &'static str = "rebac.backfill";
    /// Pause between two passes; once every tenant is done a pass reads one row.
    pub const INTERVAL: Duration = Duration::from_mins(5);
    /// Drives or nodes per transaction.
    pub const PAGE: u16 = 100;

    pub fn new(uow: Arc<dyn UnitOfWork>) -> Self {
        Self {
            uow,
            page: Self::PAGE,
        }
    }

    /// Reads `page` drives or nodes per transaction (tests use small pages).
    #[must_use]
    pub fn with_page(mut self, page: u16) -> Self {
        self.page = page.max(1);
        self
    }

    async fn pending_tenants(&self, step: BackfillStep) -> Result<Vec<TenantId>, AppError> {
        let mut tx = self.uow.begin().await?;
        tx.rebac_backfill().tenants_pending(step, 100).await
    }

    /// Backfills one page of `step` for `tenant`; returns whether the step is done here. A
    /// tenant the shard no longer holds `active` is left alone (phase 8, T5): its listing skips
    /// it from then on.
    async fn page(&self, tenant: TenantId, step: BackfillStep) -> Result<bool, AppError> {
        let mut tx = self.uow.begin().await?;
        if !tx.gate_tenant(tenant, false).await? {
            return Ok(true);
        }
        let progress = tx.rebac_backfill().progress(tenant, step).await?;
        if progress.done {
            return Ok(true);
        }
        let (ops, last, count) = match step {
            BackfillStep::Drives => self.drives_page(tx.as_mut(), tenant, progress).await?,
            BackfillStep::Nodes => self.nodes_page(tx.as_mut(), tenant, progress).await?,
        };
        enqueue(tx.as_mut(), ops).await?;
        let saved = BackfillProgress {
            after: last.or(progress.after),
            done: count < usize::from(self.page),
        };
        tx.rebac_backfill()
            .save_progress(tenant, step, saved)
            .await?;
        tx.commit().await?;
        Ok(saved.done)
    }

    async fn drives_page(
        &self,
        tx: &mut dyn Tx,
        tenant: TenantId,
        progress: BackfillProgress,
    ) -> Result<Page, AppError> {
        let after = progress.after.map(DriveId::from_uuid);
        let drives = tx
            .rebac_backfill()
            .drives_after(tenant, after, self.page)
            .await?;
        let mut ops = Vec::new();
        for drive in &drives {
            ops.extend(drive_ops(tx, drive).await?);
        }
        let last = drives.last().map(|d| d.id.as_uuid());
        Ok((ops, last, drives.len()))
    }

    async fn nodes_page(
        &self,
        tx: &mut dyn Tx,
        tenant: TenantId,
        progress: BackfillProgress,
    ) -> Result<Page, AppError> {
        let after = progress.after.map(NodeId::from_uuid);
        let nodes = tx
            .rebac_backfill()
            .nodes_after(tenant, after, self.page)
            .await?;
        let parents = nodes.iter().map(parent_of_link).collect::<Result<_, _>>()?;
        let last = nodes.last().map(|n| n.id.as_uuid());
        Ok((writes(parents), last, nodes.len()))
    }
}

/// A page's relationship writes, the last ID it read and how many rows it read.
type Page = (Vec<RelationshipOp>, Option<uuid::Uuid>, usize);

/// The writes of one drive's roles.
async fn drive_ops(tx: &mut dyn Tx, drive: &Drive) -> Result<Vec<RelationshipOp>, AppError> {
    if let DriveKind::Personal { owner } = &drive.kind {
        let organizer = drive_role(drive, owner, rustdrive_domain::DriveRole::Organizer)?;
        return Ok(writes(organizer));
    }
    let mut ops = Vec::new();
    let mut page = PageRequest::first(MEMBER_PAGE);
    loop {
        let members = tx.drives().members(drive.tenant, drive.id, &page).await?;
        for member in &members.items {
            ops.extend(writes(drive_role(drive, &member.subject, member.role)?));
        }
        match members.next {
            Some(cursor) => page = PageRequest::after(cursor, MEMBER_PAGE),
            None => return Ok(ops),
        }
    }
}

#[async_trait]
impl SingletonTask for RebacBackfill {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn interval(&self) -> Duration {
        Self::INTERVAL
    }

    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        for step in BackfillStep::ALL {
            loop {
                let tenants = self.pending_tenants(step).await?;
                if tenants.is_empty() {
                    break;
                }
                for tenant in tenants {
                    while !self.page(tenant, step).await? {
                        if !guard.still_held().await {
                            return Ok(());
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
