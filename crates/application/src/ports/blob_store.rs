//! The blob storage port (decision D2).
//!
//! Bytes are opaque here: the port never interprets or transforms them. Encryption happens before
//! bytes reach this port (phase 1). Every operation streams, so memory stays bounded by the
//! adapter's buffer size, not by object size.

use std::fmt;
use std::pin::Pin;

use async_trait::async_trait;
use bytes::Bytes;
use futures_core::Stream;

/// A stream of byte chunks, as read from or written to the blob store.
pub type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, BlobError>> + Send>>;

/// Errors every adapter maps its backend failures onto.
#[derive(Debug, thiserror::Error)]
pub enum BlobError {
    /// The key does not exist (or a multipart upload is not completed yet).
    #[error("object not found")]
    NotFound,
    /// The requested range starts at or past the end of the object.
    #[error("requested range not satisfiable")]
    RangeNotSatisfiable,
    /// The store rejected the credentials or the operation.
    #[error("permission denied by the blob store: {0}")]
    Permission(String),
    /// A multipart upload ID is unknown, aborted or already completed.
    #[error("multipart upload not found or no longer active")]
    UploadNotFound,
    /// The caller passed arguments the contract does not allow.
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    /// Network, protocol or backend failure.
    #[error("blob store transport error: {0}")]
    Transport(String),
}

/// An inclusive byte range, as in HTTP `Range: bytes=start-end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub start: u64,
    pub end_inclusive: u64,
}

impl ByteRange {
    /// Builds a range; returns `None` when `end_inclusive < start`.
    pub fn new(start: u64, end_inclusive: u64) -> Option<Self> {
        (end_inclusive >= start).then_some(Self {
            start,
            end_inclusive,
        })
    }

    /// Number of bytes the range covers.
    pub fn len(&self) -> u64 {
        self.end_inclusive - self.start + 1
    }

    /// A range always covers at least one byte.
    pub fn is_empty(&self) -> bool {
        false
    }
}

/// What `head` and `list_prefix` report about an object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectInfo {
    pub key: String,
    pub size: u64,
}

/// One page of a prefix listing, ordered by key.
#[derive(Debug, Clone, Default)]
pub struct ListPage {
    pub objects: Vec<ObjectInfo>,
    /// Pass back to `list_prefix` to read the next page; `None` on the last page.
    pub next: Option<String>,
}

/// Identifier of an in-progress multipart upload.
#[derive(Clone, PartialEq, Eq)]
pub struct UploadId(pub String);

impl fmt::Debug for UploadId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("UploadId").field(&self.0).finish()
    }
}

/// A part accepted by `upload_part`, needed to complete the upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedPart {
    /// 1-based part number.
    pub number: u16,
    pub etag: String,
}

/// The blob storage contract every adapter must meet.
///
/// The conformance suite in `rustdrive-blob-conformance` exercises every method; an adapter that
/// fails it must not be used.
#[async_trait]
pub trait BlobStore: Send + Sync + fmt::Debug {
    /// Stores `len` bytes from `body` under `key`, replacing any existing object.
    async fn put(&self, key: &str, body: ByteStream, len: u64) -> Result<(), BlobError>;

    /// Streams the whole object.
    async fn get(&self, key: &str) -> Result<ByteStream, BlobError>;

    /// Streams exactly the bytes of `range`. A range past the end of the object returns
    /// [`BlobError::RangeNotSatisfiable`]; a range that runs past the end is truncated to it.
    async fn get_range(&self, key: &str, range: ByteRange) -> Result<ByteStream, BlobError>;

    /// Reports size and existence.
    async fn head(&self, key: &str) -> Result<ObjectInfo, BlobError>;

    /// Deletes the object. Deleting a missing key succeeds.
    async fn delete(&self, key: &str) -> Result<(), BlobError>;

    /// Lists keys starting with `prefix`, at most `limit` per page.
    async fn list_prefix(
        &self,
        prefix: &str,
        next: Option<String>,
        limit: u16,
    ) -> Result<ListPage, BlobError>;

    /// Copies `from` to `to` inside the store, without streaming bytes through the caller.
    /// Returns once `to` is readable.
    async fn copy(&self, from: &str, to: &str) -> Result<(), BlobError>;

    /// Starts a multipart upload. The object stays invisible until [`Self::complete_multipart`].
    async fn create_multipart(&self, key: &str) -> Result<UploadId, BlobError>;

    /// Uploads part `number` (1-based) of `len` bytes.
    async fn upload_part(
        &self,
        key: &str,
        upload: &UploadId,
        number: u16,
        body: ByteStream,
        len: u64,
    ) -> Result<CompletedPart, BlobError>;

    /// Makes the object visible under `key`, atomically.
    async fn complete_multipart(
        &self,
        key: &str,
        upload: &UploadId,
        parts: Vec<CompletedPart>,
    ) -> Result<(), BlobError>;

    /// Abandons the upload and releases its parts.
    async fn abort_multipart(&self, key: &str, upload: &UploadId) -> Result<(), BlobError>;
}
