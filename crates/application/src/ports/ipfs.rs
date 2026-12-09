//! IPFS through a Kubo node or IPFS Cluster (phase 6, decisions C5, C7 and C9).
//!
//! The adapter (`crates/adapters/ipfs-kubo`, W2-IPFS-NODE) speaks the Kubo RPC or the Cluster
//! REST API on a private network over plain HTTP: they are operator infrastructure like RustFS
//! or Vault, reached through their own client (no proxy, no redirects, `ipfs.timeout_seconds`
//! per call, streamed bodies), never through the egress guard, and their URLs come only from
//! configuration. Errors are `AppError`s: `unavailable` for a node that cannot be reached
//! (jobs retry), `internal` for an answer that makes no sense.
//!
//! Content is added with CIDv1, raw leaves, 256 KiB chunks and the balanced layout, without
//! pinning; the caller compares the returned CID with the one it computed locally
//! (`crate::ipfs::unixfs`) and pins only on a match.

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::{Cid, IpfsMode, IpnsName, SitePath};

use crate::error::AppError;
use crate::ports::blob_store::{ByteRange, ByteStream};
use crate::ports::kms::KeyMaterial;
use crate::publishing::CiphertextStream;

/// The chunk size every add uses (Kubo's default, `size-262144`).
pub const CHUNK_SIZE: u32 = 262_144;

/// Options of [`IpfsPort::add`]. The CID version, raw leaves, chunker and layout are fixed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddOptions {
    /// A label for the node's logs (the pin record's ID); never a file name.
    pub label: Option<String>,
}

/// One file of a site directory ([`IpfsPort::add_directory`]): plaintext, published.
pub struct DirectoryEntry {
    pub path: SitePath,
    pub size: u64,
    pub content: ByteStream,
}

impl fmt::Debug for DirectoryEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DirectoryEntry")
            .field("path", &self.path)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

/// Whether the node (or the cluster) pins a CID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpfsPinStatus {
    Pinned,
    /// A cluster is still replicating it, or retrying a peer that failed (`pin_error`): a
    /// pin every allocated peer keeps failing stays `Pinning`, so callers bound how long
    /// they poll and fail the pin themselves.
    Pinning,
    NotPinned,
}

/// A key in the node's keystore.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpfsKey {
    pub name: String,
    pub ipns: IpnsName,
}

/// What the node reports when it is ready.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpfsNodeInfo {
    pub mode: IpfsMode,
    /// The node's (or the cluster peer's) peer ID.
    pub peer_id: String,
    pub version: String,
}

#[async_trait]
pub trait IpfsPort: Send + Sync + fmt::Debug {
    /// Adds stored ciphertext without pinning it and returns its CID.
    async fn add(&self, content: CiphertextStream, options: AddOptions) -> Result<Cid, AppError>;

    /// Adds a site's files as one UnixFS directory (wrap-directory) without pinning it and
    /// returns the root CID. An empty list is the empty directory (unpublish, decision C18).
    async fn add_directory(&self, entries: Vec<DirectoryEntry>) -> Result<Cid, AppError>;

    /// Pins recursively; pinning a pinned CID succeeds. `not_found` when the node no longer
    /// holds the content (garbage-collected since the add): add it again rather than retry.
    async fn pin(&self, cid: &Cid) -> Result<(), AppError>;

    /// Removes the pin; removing a missing pin succeeds.
    async fn unpin(&self, cid: &Cid) -> Result<(), AppError>;

    async fn pin_status(&self, cid: &Cid) -> Result<IpfsPinStatus, AppError>;

    /// Streams `range` of the content behind `cid` (tests and the ciphertext check, task 2.6).
    async fn cat_range(&self, cid: &Cid, range: ByteRange) -> Result<ByteStream, AppError>;

    /// Imports an Ed25519 private key (32 bytes) as `name`; returns its IPNS name. Importing
    /// a name that exists with the same key succeeds.
    async fn import_key(&self, name: &str, key: &KeyMaterial) -> Result<IpnsName, AppError>;

    /// Removes the key `name`; removing a missing key succeeds.
    async fn remove_key(&self, name: &str) -> Result<(), AppError>;

    /// The keys in the node's keystore (to re-import those a replaced node lost).
    async fn list_keys(&self) -> Result<Vec<IpfsKey>, AppError>;

    /// Points the IPNS name of key `key` at `cid`, valid for `lifetime`.
    async fn name_publish(
        &self,
        key: &str,
        cid: &Cid,
        lifetime: Duration,
    ) -> Result<IpnsName, AppError>;

    /// Answers when the node (or cluster) is reachable and ready.
    async fn readiness(&self) -> Result<IpfsNodeInfo, AppError>;
}
