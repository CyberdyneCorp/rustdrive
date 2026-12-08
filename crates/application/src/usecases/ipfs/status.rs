//! The storage state of a file (W2-IPFS-PIN, task 2.4; decision C2).
//!
//! [`file_storage`] (`GET /v1/files/{fileId}/storage`) needs `rustdrive:read` and read access
//! (404 otherwise). It reports the current version's copy in the blob store, the file's IPFS
//! pins (live ones and the newest ended one per version) and its Arweave archives. `shredded`
//! is derived at read time: a version whose blob was destroyed, or whose tenant KEK was, can no
//! longer be decrypted anywhere, so its pinned or archived ciphertext is unreadable too.

use std::collections::BTreeMap;

use rustdrive_domain::{
    Access, ArweaveArchive, Blob, BlobId, BlobState, IpfsPin, KekState, NodeId, Scope, TenantId,
    VersionId,
};

use super::pin::current_content;
use crate::context::RequestContext;
use crate::error::AppError;
use crate::uow::Tx;
use crate::usecases::{Services, access};

/// Where a file's versions are stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStorage {
    pub file: NodeId,
    /// The current version.
    pub version: VersionId,
    /// The current version's ciphertext is in the blob store (its blob is not destroyed).
    pub rustfs_present: bool,
    /// The current version's key was destroyed.
    pub rustfs_shredded: bool,
    /// Newest first, each with whether its version's key was destroyed.
    pub pins: Vec<(IpfsPin, bool)>,
    pub archives: Vec<(ArweaveArchive, bool)>,
}

/// The storage state of `file` for a caller who can read it.
pub async fn file_storage(
    s: &Services,
    ctx: &RequestContext,
    file: NodeId,
) -> Result<FileStorage, AppError> {
    ctx.require_scope(Scope::Read)?;
    access::authorize_node_for(s, ctx, file, Access::Read, Some("storage.get")).await?;
    let mut tx = s.uow.begin().await?;
    let (node, version, blob) = current_content(tx.as_mut(), ctx.tenant, file).await?;
    let pins = tx.ipfs_pins().for_file(ctx.tenant, node.id).await?;
    let archives = tx.arweave_archives().for_file(ctx.tenant, node.id).await?;
    let mut shredded = Shredded {
        tenant: ctx.tenant,
        known: BTreeMap::new(),
    };
    let current_shredded = shredded.of(tx.as_mut(), blob.id).await?;
    let mut storage = FileStorage {
        file: node.id,
        version: version.id,
        rustfs_present: blob.state == BlobState::Active,
        rustfs_shredded: current_shredded,
        pins: Vec::with_capacity(pins.len()),
        archives: Vec::with_capacity(archives.len()),
    };
    for pin in pins {
        let gone = shredded.of(tx.as_mut(), pin.blob).await?;
        storage.pins.push((pin, gone));
    }
    for archive in archives {
        let gone = shredded.of(tx.as_mut(), archive.blob).await?;
        storage.archives.push((archive, gone));
    }
    tx.rollback().await?;
    Ok(storage)
}

/// Whether `pin`'s version can no longer be decrypted, for a pin a use case just returned to
/// a caller authorized for it.
pub async fn pin_shredded(s: &Services, pin: &IpfsPin) -> Result<bool, AppError> {
    let mut tx = s.uow.begin().await?;
    let mut shredded = Shredded {
        tenant: pin.tenant,
        known: BTreeMap::new(),
    };
    let gone = shredded.of(tx.as_mut(), pin.blob).await?;
    tx.rollback().await?;
    Ok(gone)
}

/// Whether `blob`'s content can no longer be decrypted: the blob or its KEK was destroyed.
pub(super) async fn is_shredded(tx: &mut dyn Tx, blob: &Blob) -> Result<bool, AppError> {
    if blob.state == BlobState::Destroyed {
        return Ok(true);
    }
    let kek = tx.tenants().kek(blob.tenant, blob.kek_version).await?;
    Ok(kek.is_some_and(|k| k.state == KekState::Destroyed))
}

/// [`is_shredded`] per blob ID of one tenant, looked up once each.
#[derive(Debug)]
struct Shredded {
    tenant: TenantId,
    known: BTreeMap<BlobId, bool>,
}

impl Shredded {
    /// A blob that no longer exists counts as shredded: nothing can decrypt its copies.
    async fn of(&mut self, tx: &mut dyn Tx, id: BlobId) -> Result<bool, AppError> {
        if let Some(known) = self.known.get(&id) {
            return Ok(*known);
        }
        let gone = match tx.blobs().get(self.tenant, id).await? {
            Some(blob) => is_shredded(tx, &blob).await?,
            None => true,
        };
        self.known.insert(id, gone);
        Ok(gone)
    }
}
