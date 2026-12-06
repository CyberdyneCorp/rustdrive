//! What publishing ports may carry (decision C27).
//!
//! - [`CiphertextStream`] and [`CiphertextSource`]: stored ciphertext, opened only through
//!   [`BlobStore::get`]. Pins and full archives take nothing else, so a pin or an archive can
//!   never carry plaintext by construction.
//! - [`PlaintextSource`]: a published file's plaintext. Only `usecases/sites/build.rs`
//!   implements it, over the decrypting reader; `scripts/check_plaintext_boundary.py` fails if
//!   any other publishing file references that reader.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;

use crate::error::AppError;
use crate::ports::blob_store::{BlobStore, ByteStream};

/// The ciphertext of one stored object, straight from [`BlobStore::get`].
pub struct CiphertextStream {
    stream: ByteStream,
    len: u64,
}

impl CiphertextStream {
    /// Opens `object_key` (a blob's `object_key`), whose stored size is `len` bytes.
    pub async fn open(blobs: &dyn BlobStore, object_key: &str, len: u64) -> Result<Self, AppError> {
        let stream = blobs.get(object_key).await?;
        Ok(Self { stream, len })
    }

    /// The stored size in bytes (what an upload declares as its length).
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The bytes, for the adapter that sends them.
    pub fn into_stream(self) -> ByteStream {
        self.stream
    }
}

impl fmt::Debug for CiphertextStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CiphertextStream")
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

/// Stored ciphertext that can be opened more than once: an Arweave adapter reads it once to
/// sign (the deep hash covers the data) and again to upload.
#[derive(Clone)]
pub struct CiphertextSource {
    blobs: Arc<dyn BlobStore>,
    object_key: String,
    len: u64,
}

impl CiphertextSource {
    pub fn new(blobs: Arc<dyn BlobStore>, object_key: impl Into<String>, len: u64) -> Self {
        Self {
            blobs,
            object_key: object_key.into(),
            len,
        }
    }

    pub async fn open(&self) -> Result<CiphertextStream, AppError> {
        CiphertextStream::open(&*self.blobs, &self.object_key, self.len).await
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl fmt::Debug for CiphertextSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CiphertextSource")
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

/// A published file's plaintext, opened as often as the adapter needs. Implemented only by
/// the `site.build` job, after a redeemed `site.publish` confirmation.
#[async_trait]
pub trait PlaintextSource: Send + Sync + fmt::Debug {
    /// The plaintext size in bytes.
    fn len(&self) -> u64;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    async fn open(&self) -> Result<ByteStream, AppError>;
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use futures::{StreamExt, TryStreamExt, stream};

    use super::*;
    use crate::fakes::FakeBlobStore;

    #[tokio::test]
    async fn ciphertext_comes_from_the_blob_store_and_reopens() {
        let blobs = Arc::new(FakeBlobStore::default());
        let body: ByteStream = stream::iter([Ok(Bytes::from_static(b"sealed"))]).boxed();
        blobs.put("t/obj", body, 6).await.unwrap();
        let source = CiphertextSource::new(blobs.clone(), "t/obj", 6);
        for _ in 0..2 {
            let opened = source.open().await.unwrap();
            assert_eq!(opened.len(), 6);
            let bytes: Vec<Bytes> = opened.into_stream().try_collect().await.unwrap();
            assert_eq!(bytes.concat(), b"sealed");
        }
        let missing = CiphertextStream::open(&*blobs, "t/none", 0).await;
        assert!(missing.is_err());
    }
}
