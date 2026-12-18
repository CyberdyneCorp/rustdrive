//! The delete step of `blob.gc` (streams.md S9 (2)) and the singleton that runs both steps.
//!
//! Each claimed blob is finished in its own transaction: it takes the object-key lock, checks
//! that the row is still `collecting`, deletes the object unless an active blob of the tenant
//! names the same key, drops the thumbnails of the content (thumbnails TH8) and deletes the row. A crash after the object delete leaves the row
//! `collecting` for the next pass; deleting a missing object again succeeds.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{BlobState, Timestamp};

use super::mark::claim_page;
use super::report::{PassEnd, clear_gc_gauges, record_collected, record_revived};
use super::{GcDeps, GcMode, GcReport};
use crate::content::drop_thumbnails;
use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::blob_repo::GcBlob;
use crate::ports::singleton_lock::SingletonGuard;
use crate::retention::AutomaticDeletion;

/// Pause between two passes (streams.md S8).
const INTERVAL: Duration = Duration::from_mins(5);

/// The `blob.gc` singleton: claims unreferenced blobs past the grace period, then deletes them.
#[derive(Debug)]
pub struct BlobGc {
    deps: GcDeps,
    /// Where the next pass starts counting revivals: the previous count on this node, the
    /// moment this node took the lock, or (for [`BlobGc::run_once`]) its construction. Opening
    /// the window at the takeover never counts again what the previous holder counted; the
    /// revivals between its last pass and the takeover go uncounted.
    revivals_from: Mutex<Timestamp>,
    automatic: Option<Arc<AutomaticDeletion>>,
}

impl BlobGc {
    /// The singleton's lock name.
    pub const NAME: &'static str = "blob.gc";

    pub fn new(deps: GcDeps) -> Self {
        let revivals_from = Mutex::new(deps.clock.now());
        Self {
            deps,
            revivals_from,
            automatic: None,
        }
    }

    /// Runs dry while `automatic` is stopped. Every worker sets it.
    #[must_use]
    pub fn with_automatic(mut self, automatic: Arc<AutomaticDeletion>) -> Self {
        self.automatic = Some(automatic);
        self
    }

    /// One run over every candidate, page by page: the claim step, then (unless in dry-run
    /// mode) the delete step. A dry run reports every candidate.
    pub async fn run_once(&self) -> Result<GcReport, AppError> {
        self.run(None).await
    }

    /// Counts the revivals, then walks the candidates and records how the walk ended.
    async fn run(&self, guard: Option<&mut dyn SingletonGuard>) -> Result<GcReport, AppError> {
        if self.deps.settings.mode == GcMode::Off {
            return Ok(GcReport::default());
        }
        let deps = self
            .deps
            .for_pass(self.automatic.as_ref(), Self::NAME)
            .await?;
        let now = deps.clock.now();
        let mut report = GcReport {
            dry_run: deps.dry_run(),
            revived: self.count_revivals(now).await?,
            ..GcReport::default()
        };
        let walked = walk(&deps, guard, now, &mut report).await;
        report.record(PassEnd::of(&walked));
        walked.map(|_| report)
    }

    /// Counts the blobs revived since the previous count, up to `now`, and moves the window
    /// to `now`. A failed lookup leaves the window open, so the next pass counts them.
    async fn count_revivals(&self, now: Timestamp) -> Result<u64, AppError> {
        let from = *self.revivals_from();
        let revived = {
            let mut tx = self.deps.uow.begin().await?;
            tx.blobs().revived_between(from, now).await?
        };
        *self.revivals_from() = now;
        record_revived(revived);
        Ok(revived)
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

    /// Taking the lock opens the revival window; giving it up clears the gauges, which only
    /// the holder updates.
    fn lock_changed(&self, held: bool) {
        if held {
            *self.revivals_from() = self.deps.clock.now();
        } else {
            clear_gc_gauges();
        }
    }
}

/// Pages through the candidates with a cursor, so held ones (which stay marked) are passed
/// over instead of filling every page. Stops after a short page (`true`), or once `guard`
/// reports the lock lost (`false`).
async fn walk(
    deps: &GcDeps,
    mut guard: Option<&mut dyn SingletonGuard>,
    now: Timestamp,
    report: &mut GcReport,
) -> Result<bool, AppError> {
    let mut after = None;
    loop {
        let (page, next) = claim_page(deps, now, after).await?;
        report.absorb(page);
        if !report.dry_run {
            collect_all(deps, report).await?;
        }
        after = next;
        if let Some(guard) = guard.as_deref_mut()
            && !guard.still_held().await
        {
            return Ok(false);
        }
        if after.is_none() {
            return Ok(true);
        }
    }
}

/// Finishes every `collecting` blob, batch by batch, until a batch is short or finishes none.
/// Adds what it did to `report`, also when a later blob fails.
async fn collect_all(deps: &GcDeps, report: &mut GcReport) -> Result<(), AppError> {
    loop {
        let before = report.collected;
        let seen = collect_into(deps, report).await?;
        if seen < u64::from(deps.settings.batch.get()) || report.collected == before {
            return Ok(());
        }
    }
}

/// Finishes one batch of `collecting` blobs. Returns the report and how many it saw.
pub async fn collect(deps: &GcDeps) -> Result<(GcReport, u64), AppError> {
    let mut report = GcReport::default();
    let seen = collect_into(deps, &mut report).await?;
    Ok((report, seen))
}

/// Finishes one batch of `collecting` blobs into `report`. Returns how many it saw.
async fn collect_into(deps: &GcDeps, report: &mut GcReport) -> Result<u64, AppError> {
    let batch = {
        let mut tx = deps.uow.begin().await?;
        tx.blobs().collecting(deps.settings.batch.get()).await?
    };
    for blob in &batch {
        collect_one(deps, blob, report).await?;
    }
    Ok(batch.len() as u64)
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
    drop_thumbnails(tx.as_mut(), blob.tenant, &[blob.id]).await?;
    tx.blobs().finish_collection(blob.tenant, blob.id).await?;
    tx.commit().await?;
    report.collected += 1;
    if shared {
        report.shared_objects_kept += 1;
        record_collected(0);
    } else {
        report.deleted_objects += 1;
        report.reclaimed_bytes += blob.size;
        record_collected(blob.size);
    }
    Ok(())
}
