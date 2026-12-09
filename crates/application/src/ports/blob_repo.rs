//! Blob records: locators, wrapped DEKs and reference counts. Reached through
//! [`crate::uow::Tx::blobs`]. The bytes themselves go through
//! [`crate::ports::blob_store::BlobStore`].
//!
//! Blob GC (phase 7, [`crate::content::gc`]) adds the methods after `rewrap`: the object-key
//! lock every new-blob path and every object delete takes, the sweep's candidates and claims,
//! and reconciliation's view of which keys rows name.

use std::collections::HashSet;

use async_trait::async_trait;
use rustdrive_domain::{Blob, BlobId, BlobState, KekVersion, Locator, TenantId, Timestamp};

use crate::error::AppError;

/// A blob as blob GC sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcBlob {
    pub tenant: TenantId,
    pub id: BlobId,
    pub object_key: String,
    /// Plaintext size: what deleting the object reclaims, give or take the encryption overhead.
    pub size: u64,
    pub state: BlobState,
    /// When the reference count last dropped to zero; `None` for a referenced blob.
    pub marked_at: Option<Timestamp>,
}

/// Where a walk over GC candidates resumes: after this mark time and blob ID, in the
/// candidates' order (`marked_at`, then `id`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GcCursor {
    pub marked_at: Timestamp,
    pub id: BlobId,
}

/// A tenant whose objects reconciliation walks: they sit under `t/{short_id}/` and
/// `staging/{short_id}/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcTenant {
    pub id: TenantId,
    pub short_id: String,
}

/// An active blob's object key, in reconciliation's walk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyedBlob {
    pub id: BlobId,
    pub object_key: String,
}

/// Bounds of a key-order walk: keys after `after` (exclusive) up to `upto` (inclusive), both
/// optional, in byte order, below `prefix`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyRange<'a> {
    pub prefix: &'a str,
    pub after: Option<&'a str>,
    pub upto: Option<&'a str>,
}

#[async_trait]
pub trait BlobRepo: Send {
    async fn get(&mut self, tenant: TenantId, id: BlobId) -> Result<Option<Blob>, AppError>;

    /// The tenant's readable blob with this locator, locked until the transaction ends. A
    /// destroyed blob, or one whose KEK was destroyed, is never returned.
    async fn find_by_locator(
        &mut self,
        tenant: TenantId,
        locator: &Locator,
    ) -> Result<Option<Blob>, AppError>;

    /// Inserts `blob`, or returns the existing blob with the same locator (a concurrent upload
    /// of the same content won; the caller drops its staged copy). Confidential blobs have no
    /// locator and are always inserted. Unreadable blobs never dedup: a blob under a destroyed
    /// KEK is marked destroyed (losing its locator) before the insert.
    async fn insert_or_get(&mut self, blob: &Blob) -> Result<Blob, AppError>;

    /// Adds `delta` to the reference count and returns the new count. Fails rather than go
    /// below zero, and with `conflict` when it adds a reference to a blob being collected. A
    /// drop to zero marks the blob as a GC candidate (keeping an earlier mark); a marked blob
    /// that gains a reference is unmarked and its revival time recorded.
    async fn add_refs(&mut self, tenant: TenantId, id: BlobId, delta: i64)
    -> Result<u64, AppError>;

    /// Crypto-shreds: erases the wrapped DEK and the locator and marks the blob destroyed, so
    /// the same content uploaded again becomes a new blob. Only active blobs need unique
    /// object keys: the new blob may reuse the destroyed one's convergent object key.
    async fn destroy(&mut self, tenant: TenantId, id: BlobId) -> Result<(), AppError>;

    /// Live blobs whose DEK is not wrapped by `target` yet, in ID order after `after`: the
    /// rotation job's next batch.
    async fn needing_rewrap(
        &mut self,
        tenant: TenantId,
        target: KekVersion,
        after: Option<BlobId>,
        limit: u16,
    ) -> Result<Vec<Blob>, AppError>;

    async fn rewrap(
        &mut self,
        tenant: TenantId,
        id: BlobId,
        wrapped_dek: &[u8],
        version: KekVersion,
    ) -> Result<(), AppError>;

    /// Serializes everything that writes or deletes `object_key` in the blob store, until the
    /// transaction ends: a new blob's commit and blob GC's deletes take it before they check
    /// the object or the rows naming it.
    async fn lock_object_key(&mut self, tenant: TenantId, object_key: &str)
    -> Result<(), AppError>;

    /// Unreferenced blobs, across tenants, marked at or before `marked_before` and not being
    /// collected yet, oldest mark first (then by ID), after `after` when given, at most
    /// `limit`. Locked until the transaction ends; rows another transaction holds (a dedup hit
    /// in progress) are skipped.
    async fn gc_candidates(
        &mut self,
        marked_before: Timestamp,
        after: Option<GcCursor>,
        limit: u16,
    ) -> Result<Vec<GcBlob>, AppError>;

    /// Moves the tenant's blobs `ids` that are still unreferenced to `collecting`, erasing
    /// their locator so dedup can no longer find them. Returns the ones moved.
    async fn claim_for_collection(
        &mut self,
        tenant: TenantId,
        ids: &[BlobId],
    ) -> Result<Vec<BlobId>, AppError>;

    /// Blobs being collected, across tenants, in (tenant, ID) order, at most `limit`.
    async fn collecting(&mut self, limit: u16) -> Result<Vec<GcBlob>, AppError>;

    /// The tenant's active blob whose object is `object_key`, if any.
    async fn active_holder_of_key(
        &mut self,
        tenant: TenantId,
        object_key: &str,
    ) -> Result<Option<BlobId>, AppError>;

    /// Deletes the row of a blob being collected. `false` if it is not being collected.
    async fn finish_collection(&mut self, tenant: TenantId, id: BlobId) -> Result<bool, AppError>;

    /// How many blobs, across tenants, were revived (a marked blob regained a reference)
    /// after `after` and at or before `upto`: `rustdrive_gc_revived_total`.
    async fn revived_between(&mut self, after: Timestamp, upto: Timestamp)
    -> Result<u64, AppError>;

    /// Every tenant, for reconciliation.
    async fn gc_tenants(&mut self) -> Result<Vec<GcTenant>, AppError>;

    /// The tenant's active blobs whose keys lie in `range`, in byte order, at most `limit`.
    async fn active_keys(
        &mut self,
        tenant: TenantId,
        range: KeyRange<'_>,
        limit: u16,
    ) -> Result<Vec<KeyedBlob>, AppError>;

    /// The subset of `keys` that something in the database names: a blob row in any state,
    /// an upload's staging key, or a staged S3 part (live, or orphaned and awaiting its own
    /// cleanup).
    async fn referenced_keys(
        &mut self,
        tenant: TenantId,
        keys: &[String],
    ) -> Result<HashSet<String>, AppError>;

    /// Records that reconciliation saw `keys` as orphans at `now` and returns, for each, when
    /// it was first seen (`now` for a new sighting).
    async fn sight_orphans(
        &mut self,
        tenant: TenantId,
        keys: &[String],
        now: Timestamp,
    ) -> Result<Vec<(String, Timestamp)>, AppError>;

    /// Forgets the sighting of `object_key` (deleted, or named again).
    async fn forget_orphan(&mut self, tenant: TenantId, object_key: &str) -> Result<(), AppError>;

    /// Forgets the tenant's sightings not refreshed since `seen_before`: those objects are gone
    /// or named again. Returns how many.
    async fn prune_orphan_sightings(
        &mut self,
        tenant: TenantId,
        seen_before: Timestamp,
    ) -> Result<u64, AppError>;
}
