//! The delete step of `blob.gc` (streams.md S9 (2)) and the singleton that runs both steps.
//!
//! Each claimed blob is finished in its own transaction: it takes the object-key lock, checks
//! that the row is still `collecting`, deletes the object unless an active blob of the tenant
//! names the same key, and deletes the row. A crash after the object delete leaves the row
//! `collecting` for the next pass; deleting a missing object again succeeds.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{BlobState, Timestamp};

use super::mark::claim_page;
use super::{GcDeps, GcMode, GcReport};
use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::blob_repo::GcBlob;
use crate::ports::singleton_lock::SingletonGuard;

/// Pause between two passes (streams.md S8).
const INTERVAL: Duration = Duration::from_mins(5);

/// The `blob.gc` singleton: claims unreferenced blobs past the grace period, then deletes them.
#[derive(Debug)]
pub struct BlobGc {
    deps: GcDeps,
    /// Where the next pass starts counting revivals: the previous finished pass on this node,
    /// or the node's start. A node that takes the lock over may count again the revivals the
    /// previous holder counted since then.
    revivals_from: Mutex<Timestamp>,
}

impl BlobGc {
    /// The singleton's lock name.
    pub const NAME: &'static str = "blob.gc";

    pub fn new(deps: GcDeps) -> Self {
        let revivals_from = Mutex::new(deps.clock.now());
        Self {
            deps,
            revivals_from,
        }
    }

    /// One run over every candidate, page by page: the claim step, then (unless in dry-run
    /// mode) the delete step. A dry run reports every candidate.
    pub async fn run_once(&self) -> Result<GcReport, AppError> {
        self.run(None).await
    }

    /// Pages through the candidates with a cursor, so held ones (which stay marked) are passed
    /// over instead of filling every page. Stops after a short page, or once `guard` reports
    /// the lock lost.
    async fn run(&self, mut guard: Option<&mut dyn SingletonGuard>) -> Result<GcReport, AppError> {
        if self.deps.settings.mode == GcMode::Off {
            return Ok(GcReport::default());
        }
        let now = self.deps.clock.now();
        let mut report = GcReport {
            dry_run: self.deps.dry_run(),
            revived: self.revivals(now).await?,
            ..GcReport::default()
        };
        let mut after = None;
        loop {
            let (page, next) = claim_page(&self.deps, now, after).await?;
            report.absorb(page);
            if !report.dry_run {
                report.absorb(collect_all(&self.deps).await?);
            }
            after = next;
            let still_held = match guard.as_deref_mut() {
                Some(guard) => guard.still_held().await,
                None => true,
            };
            if after.is_none() || !still_held {
                *self.revivals_from() = now;
                report.record();
                return Ok(report);
            }
        }
    }

    /// The blobs revived since the previous finished pass, up to `now`. A pass that fails
    /// leaves the window open, so the next one counts them.
    async fn revivals(&self, now: Timestamp) -> Result<u64, AppError> {
        let from = *self.revivals_from();
        let mut tx = self.deps.uow.begin().await?;
        tx.blobs().revived_between(from, now).await
    }

    fn revivals_from(&self) -> MutexGuard<'_, Timestamp> {
        self.revivals_from
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait]
impl SingletonTask for BlobGc {
    fn name(&self) -> &'static str {
        Self::NAME
    }

    fn interval(&self) -> Duration {
        INTERVAL
    }

    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        self.run(Some(guard)).await.map(drop)
    }
}

/// Finishes every `collecting` blob, batch by batch, until a batch is short or finishes none.
async fn collect_all(deps: &GcDeps) -> Result<GcReport, AppError> {
    let mut report = GcReport::default();
    loop {
        let (batch, seen) = collect(deps).await?;
        let progressed = batch.collected > 0;
        report.absorb(batch);
        if seen < u64::from(deps.settings.batch.get()) || !progressed {
            return Ok(report);
        }
    }
}

/// Finishes one batch of `collecting` blobs. Returns the report and how many it saw.
pub async fn collect(deps: &GcDeps) -> Result<(GcReport, u64), AppError> {
    let batch = {
        let mut tx = deps.uow.begin().await?;
        tx.blobs().collecting(deps.settings.batch.get()).await?
    };
    let mut report = GcReport::default();
    for blob in &batch {
        collect_one(deps, blob, &mut report).await?;
    }
    Ok((report, batch.len() as u64))
}

/// Deletes one claimed blob's object (unless an active blob shares it) and its row.
async fn collect_one(deps: &GcDeps, blob: &GcBlob, report: &mut GcReport) -> Result<(), AppError> {
    let mut tx = deps.uow.begin().await?;
    tx.blobs()
        .lock_object_key(blob.tenant, &blob.object_key)
        .await?;
    let current = tx.blobs().get(blob.tenant, blob.id).await?;
    if current.is_none_or(|b| b.state != BlobState::Collecting) {
        return Ok(());
    }
    let shared = tx
        .blobs()
        .active_holder_of_key(blob.tenant, &blob.object_key)
        .await?
        .is_some();
    if !shared {
        deps.store.delete(&blob.object_key).await?;
    }
    tx.blobs().finish_collection(blob.tenant, blob.id).await?;
    tx.commit().await?;
    report.collected += 1;
    if shared {
        report.shared_objects_kept += 1;
    } else {
        report.deleted_objects += 1;
        report.reclaimed_bytes += blob.size;
    }
    Ok(())
}
