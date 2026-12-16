//! Blob GC (phase 7, streams.md S8, S9, S11): reclaims the objects of blobs no version
//! references any more, and blob-store objects no row names.
//!
//! | Piece | What it does |
//! | --- | --- |
//! | marking | The `blobs_gc_mark` trigger (migration 1000) marks a blob when its count drops to zero, unmarks it on a dedup hit, and refuses a new reference to a blob being collected |
//! | [`BlobGc`] (`blob.gc`) | [`mark`]: claims candidates past the grace period that no [`BlobHolds`] source holds (state `collecting`, no locator). [`sweep`]: per claimed blob, under the object-key lock, deletes the object unless an active blob names the same key, then the row |
//! | [`BlobReconcile`] (`blob.reconcile`) | Lists the store by tenant prefix, deletes objects nothing names once they stayed orphans for the grace period, and reports active blobs whose object is missing (never repairs them) |
//! | [`keep_new_object`] | What every new-blob path does inside its commit transaction: takes the object-key lock, then copies its staged object again if a sweep deleted the key meanwhile |
//!
//! # Why the object-key lock
//!
//! Convergent content always gets the same object key, and a shredded or collected row may name
//! the key a live blob now uses. A sweep that re-checked the rows and then deleted the object
//! could delete what a concurrent upload of the same content has just written. Both sides
//! therefore serialize on a transaction-scoped advisory lock over `(tenant, object key)`: the
//! sweep checks for an active holder only once it holds the lock, and an upload checks that its
//! object exists only once it holds it. Whichever commits first, the other sees its effect.
//! Staging objects are deleted only after the upload's commit, so the copy can always be redone.
//!
//! # Modes
//!
//! [`GcMode::Off`] does nothing; [`GcMode::DryRun`] (the default) reports what would be
//! collected or deleted and changes nothing (the claim step does not run);
//! [`GcMode::Enforce`] deletes, unless automatic deletion is stopped
//! ([`AutomaticDeletion`], retention R17 and R18): then the pass is a dry run. The worker wires both singletons with the `gc.*` settings and
//! the Postgres holds (`wiring/blob_gc.rs`); the passes record the `rustdrive_gc_*` metrics
//! ([`report`]).

mod holds;
pub mod mark;
mod reconcile;
pub mod report;
pub mod sweep;

#[cfg(test)]
mod tests;

use std::num::NonZeroU16;
use std::sync::Arc;
use std::time::Duration;

use rustdrive_domain::{Blob, Timestamp};

pub use holds::{BlobHolds, HoldSource, NoHolds};
pub use reconcile::BlobReconcile;
pub use report::{
    GcReport, MissingObject, PassEnd, ReconcileReport, clear_gc_gauges, clear_reconcile_gauges,
    register_metrics,
};
pub use sweep::BlobGc;

use super::{StagedBlob, copy_staged};
use crate::error::AppError;
use crate::ports::blob_store::BlobError;
use crate::ports::{BlobStore, Clock};
use crate::retention::AutomaticDeletion;
use crate::uow::{Tx, UnitOfWork};

/// What GC does when it runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GcMode {
    Off,
    /// Reports and changes nothing.
    #[default]
    DryRun,
    Enforce,
}

/// `gc.batch` when unset (streams.md S8).
const DEFAULT_BATCH: NonZeroU16 = match NonZeroU16::new(500) {
    Some(batch) => batch,
    None => NonZeroU16::MIN,
};

/// GC settings (`gc.*`, streams.md S8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GcSettings {
    pub mode: GcMode,
    /// How long a blob stays unreferenced, or an object an orphan, before it is deleted.
    pub grace: Duration,
    /// Rows or objects handled per batch. Never zero: a zero batch would never make progress.
    pub batch: NonZeroU16,
}

impl Default for GcSettings {
    fn default() -> Self {
        Self {
            mode: GcMode::default(),
            grace: Duration::from_hours(168),
            batch: DEFAULT_BATCH,
        }
    }
}

/// What both GC singletons work with.
#[derive(Debug, Clone)]
pub struct GcDeps {
    pub uow: Arc<dyn UnitOfWork>,
    pub store: Arc<dyn BlobStore>,
    pub clock: Arc<dyn Clock>,
    pub holds: Arc<dyn BlobHolds>,
    pub settings: GcSettings,
}

impl GcDeps {
    /// The latest mark or first sighting old enough to act on at `now`.
    pub(crate) fn cutoff(&self, now: Timestamp) -> Timestamp {
        now - self.settings.grace
    }

    pub(crate) fn dry_run(&self) -> bool {
        self.settings.mode == GcMode::DryRun
    }

    /// What a pass of `task` works with: these, as a dry run while `automatic` is stopped.
    pub(crate) async fn for_pass(
        &self,
        automatic: Option<&Arc<AutomaticDeletion>>,
        task: &'static str,
    ) -> Result<Self, AppError> {
        let mut deps = self.clone();
        let enforced = deps.settings.mode == GcMode::Enforce;
        if enforced && !crate::retention::allows(automatic, task).await? {
            deps.settings.mode = GcMode::DryRun;
        }
        Ok(deps)
    }
}

/// Makes sure the object of `blob`, a blob this transaction inserted, exists when the
/// transaction commits: takes the object-key lock (held until the transaction ends), then
/// copies `staged` to the blob's key again if a sweep deleted it after the upload's first copy.
/// The caller deletes the staging object only after its commit.
pub async fn keep_new_object(
    tx: &mut dyn Tx,
    store: &dyn BlobStore,
    blob: &Blob,
    staged: &StagedBlob,
) -> Result<(), AppError> {
    tx.blobs()
        .lock_object_key(blob.tenant, &blob.object_key)
        .await?;
    match store.head(&blob.object_key).await {
        Ok(_) => Ok(()),
        Err(BlobError::NotFound) => copy_staged(store, staged, &blob.object_key).await,
        Err(err) => Err(err.into()),
    }
}
