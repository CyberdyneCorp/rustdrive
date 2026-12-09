//! What a GC or reconciliation pass did, or in dry-run mode would do. The metrics of
//! streams.md S12 (`rustdrive_gc_*`) are derived from these by a later phase-7 stream.

use rustdrive_domain::{BlobId, TenantId};

use crate::ports::blob_repo::GcBlob;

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
        self.would_collect.extend(other.would_collect);
    }
}

/// An active blob whose object is not in the blob store. Reported, never repaired.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingObject {
    pub tenant: TenantId,
    pub blob: BlobId,
    pub object_key: String,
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
