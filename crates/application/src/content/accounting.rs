//! A stored version's two counts, kept together (quotas Q9): its blob's reference count
//! (decision D3) and its logical bytes in the usage counters. Every version insert goes
//! through [`reference_version`] and every version removal through [`release_versions`], so no
//! site can change one without the other (`scripts/check_version_accounting.py` fails on a
//! direct `add_refs` call elsewhere).
//!
//! A thumbnail's picture (thumbnails TH7) is a blob with one reference and no bytes in anyone's
//! usage: [`reference_thumbnail`] takes it, and [`drop_thumbnails`], the one function that ends
//! thumbnails (TH8), releases it.
//!
//! The usage row is locked before the blob row, in every transaction, so a copy of several
//! files and a concurrent commit never wait on each other's rows in opposite orders.

use rustdrive_domain::{BlobId, SubjectId, TenantId, Thumbnail, Version};

use crate::error::AppError;
use crate::ports::tree_repo::DeletedVersion;
use crate::quota::{self, Meter};
use crate::uow::Tx;

/// How a new version's bytes are counted.
#[derive(Debug, Clone, Copy)]
pub enum Charge<'a> {
    /// Refused with `quota_exceeded` past the tenant's limit or the creator's cap: uploads
    /// without a reservation, copies, version restores, file-request uploads.
    Checked,
    /// Never refused: the safe-save merge, which releases at least what it adds.
    Unchecked,
    /// A resumable session's commit: the bytes are stored and the session's reservation
    /// (`length` bytes taken by `reserver`) ends; never refused.
    Settled {
        reserver: &'a SubjectId,
        length: u64,
    },
}

/// Counts the inserted `version`: its bytes against its creator (per `charge`), then one more
/// reference to its blob.
pub async fn reference_version(
    tx: &mut dyn Tx,
    meter: Meter<'_>,
    version: &Version,
    charge: Charge<'_>,
) -> Result<(), AppError> {
    let (tenant, creator, size) = (version.tenant, &version.created_by, version.size);
    match charge {
        Charge::Checked => quota::charge(tx, meter, tenant, creator, size).await?,
        Charge::Unchecked => quota::charge_unchecked(tx, meter, tenant, creator, size).await?,
        Charge::Settled { reserver, length } => {
            quota::settle(tx, meter, tenant, (creator, size), (reserver, length)).await?;
        }
    }
    tx.blobs().add_refs(tenant, version.blob, 1).await?;
    Ok(())
}

/// Releases deleted versions: their bytes from their creators' usage, then one reference each
/// to their blobs.
pub async fn release_versions(
    tx: &mut dyn Tx,
    meter: Meter<'_>,
    tenant: TenantId,
    versions: &[DeletedVersion],
) -> Result<(), AppError> {
    let sizes: Vec<(SubjectId, u64)> = versions
        .iter()
        .map(|v| (v.created_by.clone(), v.size))
        .collect();
    quota::release(tx, meter, tenant, &sizes).await?;
    for version in versions {
        tx.blobs().add_refs(tenant, version.blob, -1).await?;
    }
    Ok(())
}

/// The one reference of a thumbnail's `picture`, taken in the transaction that records it.
/// Thumbnails are not charged to anyone (TH11), so no usage changes.
pub async fn reference_thumbnail(
    tx: &mut dyn Tx,
    tenant: TenantId,
    picture: BlobId,
) -> Result<(), AppError> {
    tx.blobs().add_refs(tenant, picture, 1).await?;
    Ok(())
}

/// Ends the thumbnails of `sources`, every size (TH8): deletes their records, destroys each
/// picture's key, so it is unreadable when the transaction commits, and releases its one
/// reference, so blob GC collects its object after the grace period. Called in the same
/// transaction as the change that ends the source: a blob shred, blob GC deleting the source's
/// row, an operator's purge. Usage does not change (TH11). Returns the dropped records.
pub async fn drop_thumbnails(
    tx: &mut dyn Tx,
    tenant: TenantId,
    sources: &[BlobId],
) -> Result<Vec<Thumbnail>, AppError> {
    let dropped = tx.thumbnails().drop_by_source(tenant, sources).await?;
    for picture in dropped.iter().filter_map(Thumbnail::blob) {
        tx.blobs().destroy(tenant, picture).await?;
        tx.blobs().add_refs(tenant, picture, -1).await?;
    }
    Ok(dropped)
}
