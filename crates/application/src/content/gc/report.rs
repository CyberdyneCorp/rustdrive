//! What a GC or reconciliation pass did, or in dry-run mode would do, and the `rustdrive_gc_*`
//! metrics derived from it (streams.md S12, `deploy/observability/metrics.yaml`).
//!
//! Each pass records its report once it ends ([`GcReport::record`],
//! [`ReconcileReport::record`]); a hold's skip is recorded by the [`super::BlobHolds`]
//! implementation that knows its source ([`record_held`]).

use metrics::{counter, describe_counter, describe_gauge, gauge};
use rustdrive_domain::{BlobId, TenantId};

use super::HoldSource;
use crate::ports::blob_repo::GcBlob;

pub const CANDIDATES: &str = "rustdrive_gc_candidates";
pub const DELETED: &str = "rustdrive_gc_deleted_total";
pub const RECLAIMED_BYTES: &str = "rustdrive_gc_reclaimed_bytes_total";
pub const REVIVED: &str = "rustdrive_gc_revived_total";
pub const HELD: &str = "rustdrive_gc_held_total";
pub const ORPHANS_DELETED: &str = "rustdrive_gc_orphans_deleted_total";
pub const MISSING_OBJECTS: &str = "rustdrive_gc_missing_objects";
pub const DRY_RUN_BYTES: &str = "rustdrive_gc_dry_run_bytes";

/// Describes every GC metric and records it at zero, so a worker's `/metrics` lists them all
/// before the first pass (the contract's exposure check, and alerts that compare with zero).
pub fn register_metrics() {
    describe_gauge!(
        CANDIDATES,
        "Blobs marked as GC candidates at the last sweep"
    );
    describe_counter!(DELETED, "Blobs deleted by the GC");
    describe_counter!(
        RECLAIMED_BYTES,
        metrics::Unit::Bytes,
        "Stored bytes reclaimed by the GC"
    );
    describe_counter!(REVIVED, "GC candidates referenced again before collection");
    describe_counter!(
        HELD,
        "GC candidates kept past the grace period by a hold, by hold source"
    );
    describe_counter!(
        ORPHANS_DELETED,
        "Store objects without a blob row deleted by reconciliation"
    );
    describe_gauge!(
        MISSING_OBJECTS,
        "Blob rows whose store object was missing at the last reconciliation"
    );
    describe_gauge!(
        DRY_RUN_BYTES,
        metrics::Unit::Bytes,
        "Bytes the last dry-run sweep would have reclaimed"
    );
    gauge!(CANDIDATES).set(0.0);
    for name in [DELETED, RECLAIMED_BYTES, REVIVED, ORPHANS_DELETED] {
        counter!(name).absolute(0);
    }
    for source in HoldSource::ALL {
        counter!(HELD, "source" => source.as_str()).absolute(0);
    }
    gauge!(MISSING_OBJECTS).set(0.0);
    gauge!(DRY_RUN_BYTES).set(0.0);
}

/// Counts candidates a hold kept, one per blob, under the source that held it.
pub fn record_held(sources: impl IntoIterator<Item = HoldSource>) {
    for source in sources {
        counter!(HELD, "source" => source.as_str()).increment(1);
    }
}

/// One `blob.gc` pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GcReport {
    pub dry_run: bool,
    /// Unreferenced blobs past the grace period that the pass looked at.
    pub candidates: u64,
    /// Candidates a hold kept.
    pub held: u64,
    /// Candidates moved to `collecting`.
    pub claimed: u64,
    /// Collected blobs whose row was deleted.
    pub collected: u64,
    /// Objects deleted from the blob store.
    pub deleted_objects: u64,
    /// Plaintext bytes of the deleted objects.
    pub reclaimed_bytes: u64,
    /// Collected blobs whose object stayed, because an active blob names the same key.
    pub shared_objects_kept: u64,
    /// Marked blobs that gained a reference again since the previous pass.
    pub revived: u64,
    /// Dry run: the blobs enforce mode would claim and delete.
    pub would_collect: Vec<GcBlob>,
}

impl GcReport {
    /// Dry run: the plaintext bytes enforce mode would reclaim.
    pub fn would_collect_bytes(&self) -> u64 {
        self.would_collect.iter().map(|b| b.size).sum()
    }

    /// Adds the counts of a later batch of the same pass.
    pub(crate) fn absorb(&mut self, other: GcReport) {
        self.candidates += other.candidates;
        self.held += other.held;
        self.claimed += other.claimed;
        self.collected += other.collected;
        self.deleted_objects += other.deleted_objects;
        self.reclaimed_bytes += other.reclaimed_bytes;
        self.shared_objects_kept += other.shared_objects_kept;
        self.revived += other.revived;
        self.would_collect.extend(other.would_collect);
    }

    /// Records the pass in the GC metrics and logs it. `rustdrive_gc_dry_run_bytes` changes on
    /// dry runs only, so it keeps the last dry run's estimate.
    #[allow(
        clippy::cast_precision_loss,
        reason = "gauges are f64; counts and byte totals stay far below 2^53"
    )]
    pub fn record(&self) {
        gauge!(CANDIDATES).set(self.candidates as f64);
        counter!(DELETED).increment(self.collected);
        counter!(RECLAIMED_BYTES).increment(self.reclaimed_bytes);
        counter!(REVIVED).increment(self.revived);
        if self.dry_run {
            gauge!(DRY_RUN_BYTES).set(self.would_collect_bytes() as f64);
        }
        self.log();
    }

    /// One `info` line per pass; a dry run also logs each blob it would collect at `debug`.
    fn log(&self) {
        self.would_collect.iter().for_each(log_would_collect);
        tracing::info!(
            dry_run = self.dry_run,
            candidates = self.candidates,
            held = self.held,
            collected = self.collected,
            reclaimed_bytes = self.reclaimed_bytes,
            would_collect = self.would_collect.len(),
            would_collect_bytes = self.would_collect_bytes(),
            revived = self.revived,
            "blob.gc pass"
        );
    }
}

/// An active blob whose object is not in the blob store. Reported, never repaired.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingObject {
    pub tenant: TenantId,
    pub blob: BlobId,
    pub object_key: String,
}

impl MissingObject {
    fn log(&self) {
        tracing::error!(
            tenant = %self.tenant,
            blob = %self.blob,
            object_key = %self.object_key,
            "blob.reconcile: the object of an active blob is missing from the blob store"
        );
    }
}

/// One `blob.reconcile` pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    pub dry_run: bool,
    /// Objects listed.
    pub objects: u64,
    /// Objects nothing names, seen this pass.
    pub orphans_seen: u64,
    /// Orphans deleted (an orphan for the whole grace period).
    pub orphans_deleted: u64,
    /// Dry run: the orphans enforce mode would delete, by tenant and key.
    pub would_delete: Vec<(TenantId, String)>,
    /// Active blobs whose object is missing.
    pub missing: Vec<MissingObject>,
}

impl ReconcileReport {
    /// Records the pass in the GC metrics and logs it, with every missing object and its blob
    /// ID: the row stays, and the `rustdrive_gc_missing_objects` alert sends an operator to the
    /// log.
    #[allow(
        clippy::cast_precision_loss,
        reason = "gauges are f64; the count stays far below 2^53"
    )]
    pub fn record(&self) {
        counter!(ORPHANS_DELETED).increment(self.orphans_deleted);
        gauge!(MISSING_OBJECTS).set(self.missing.len() as f64);
        for missing in &self.missing {
            missing.log();
        }
        self.log();
    }

    /// One `info` line per pass; a dry run also logs each orphan it would delete at `debug`.
    fn log(&self) {
        self.would_delete.iter().for_each(log_would_delete);
        tracing::info!(
            dry_run = self.dry_run,
            objects = self.objects,
            orphans_seen = self.orphans_seen,
            orphans_deleted = self.orphans_deleted,
            would_delete = self.would_delete.len(),
            missing = self.missing.len(),
            "blob.reconcile pass"
        );
    }
}

fn log_would_collect(blob: &GcBlob) {
    tracing::debug!(tenant = %blob.tenant, blob = %blob.id, size = blob.size,
        "blob.gc dry run: would collect");
}

fn log_would_delete((tenant, key): &(TenantId, String)) {
    tracing::debug!(%tenant, object_key = %key, "blob.reconcile dry run: would delete");
}
