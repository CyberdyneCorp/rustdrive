//! The delete step of `blob.gc` (streams.md S9 (2)) and the singleton that runs both steps.
//!
//! Each claimed blob is finished in its own transaction: it takes the object-key lock, checks
//! that the row is still `collecting`, deletes the object unless an active blob of the tenant
//! names the same key, and deletes the row. A crash after the object delete leaves the row
//! `collecting` for the next pass; deleting a missing object again succeeds.

use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::BlobState;

use super::mark::claim;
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
}

impl BlobGc {
    pub fn new(deps: GcDeps) -> Self {
        Self { deps }
    }

    /// One pass over one batch: the claim step, then (unless in dry-run mode) the delete step.
    pub async fn run_once(&self) -> Result<GcReport, AppError> {
        Ok(self.pass().await?.0)
    }

    /// The pass's report, and whether a full batch suggests more work.
    async fn pass(&self) -> Result<(GcReport, bool), AppError> {
        if self.deps.settings.mode == GcMode::Off {
            return Ok((GcReport::default(), false));
        }
        let mut report = claim(&self.deps, self.deps.clock.now()).await?;
        let batch = u64::from(self.deps.settings.batch);
        if report.dry_run {
            return Ok((report, false));
        }
        let (collected, seen) = collect(&self.deps).await?;
        let more = report.candidates == batch || seen == batch;
        report.absorb(collected);
        Ok((report, more))
    }
}

#[async_trait]
impl SingletonTask for BlobGc {
    fn name(&self) -> &'static str {
        "blob.gc"
    }

    fn interval(&self) -> Duration {
        INTERVAL
    }

    /// Batches until one comes back short or the lock is lost. A dry run reports one batch.
    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        while self.pass().await?.1 && guard.still_held().await {}
        Ok(())
    }
}

/// Finishes one batch of `collecting` blobs. Returns the report and how many it saw.
pub async fn collect(deps: &GcDeps) -> Result<(GcReport, u64), AppError> {
    let batch = {
        let mut tx = deps.uow.begin().await?;
        tx.blobs().collecting(deps.settings.batch).await?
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
