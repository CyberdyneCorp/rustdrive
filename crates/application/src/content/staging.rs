//! Encrypt to staging: plaintext → segmented AEAD → a multipart upload in the blob store.
//!
//! Memory stays bounded whatever the content size: the encryptor holds at most one segment
//! of plaintext and the writer one preallocated buffer of just under two parts of ciphertext
//! (about 11 MiB with the 5 MiB S3 minimum part), plus the part being uploaded. A writer can be checkpointed at a segment boundary and resumed on another
//! node, which is how tus chunks continue one blob.

use std::mem;
use std::sync::Arc;

use bytes::Bytes;
use futures::StreamExt;
use rustdrive_crypto::{
    ContentHash, Dek, Encryptor, EncryptorState, Header, MAX_HEADER_LEN, ResumableSha256, TAG_LEN,
};
use rustdrive_domain::CHUNK_MULTIPLE;

use super::crypto_err;
use crate::error::{AppError, ErrorCode};
use crate::ports::BlobStore;
use crate::ports::blob_store::{
    BlobError, ByteRange, ByteStream, CompletedPart, UploadId as MultipartId,
};

/// Smallest part the blob store accepts, except for the last one (the S3 minimum).
#[allow(
    clippy::cast_possible_truncation,
    reason = "5 MiB fits every target's usize"
)]
pub const MIN_PART_SIZE: usize = CHUNK_MULTIPLE as usize;

/// Content stored under a staging key by [`StagingWriter::finish`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedBlob {
    pub key: String,
    /// SHA-256 of the plaintext.
    pub hash: ContentHash,
    pub plaintext_len: u64,
    /// Stored size: header, segments and tags.
    pub ciphertext_len: u64,
    pub segment_size: u32,
}

/// A blob whose parts are all uploaded but whose multipart upload is not completed yet, from
/// [`StagingWriter::finish_parts`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedParts {
    /// What the staging key holds once [`complete_parts`] ran.
    pub blob: StagedBlob,
    pub multipart: MultipartId,
    pub parts: Vec<CompletedPart>,
}

/// Where a writer stopped, so the next chunk can continue the same blob on any node.
///
/// It holds no key and no plaintext. It does hold the plaintext hash state of the bytes so
/// far, so callers store it sealed (design: "sealed under the tenant KEK").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagingCheckpoint {
    pub multipart: MultipartId,
    pub parts: Vec<CompletedPart>,
    /// [`EncryptorState::to_bytes`].
    pub encryptor: Vec<u8>,
    /// [`ResumableSha256::checkpoint`].
    pub hash: Vec<u8>,
    /// Plaintext bytes stored so far.
    pub plaintext_len: u64,
}

/// A multipart upload that is aborted when dropped while armed, so a cancelled request (the
/// future is dropped) or a failed finish never leaves parts no one knows about.
struct MultipartGuard {
    store: Arc<dyn BlobStore>,
    key: String,
    id: MultipartId,
    armed: bool,
}

impl MultipartGuard {
    /// Aborts now, instead of in the background on drop.
    async fn abort(mut self) -> Result<(), AppError> {
        self.armed = false;
        Ok(self.store.abort_multipart(&self.key, &self.id).await?)
    }
}

impl Drop for MultipartGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // Without a runtime (never the case in the server) the parts stay behind.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (store, key, id) = (self.store.clone(), self.key.clone(), self.id.clone());
        runtime.spawn(async move {
            // Best effort: nothing is waiting for the result.
            let _ = store.abort_multipart(&key, &id).await;
        });
    }
}

/// Streams plaintext into an encrypted multipart upload under one staging key.
///
/// Call [`Self::finish`] to complete the object, [`Self::checkpoint`] to stop at a chunk
/// boundary, or [`Self::abort`] to release the parts.
///
/// A writer from [`Self::start`] owns its multipart upload until its first checkpoint: if it is
/// dropped (a cancelled request) or its finish fails, the parts are aborted, because no one
/// else knows the multipart ID. A writer from [`Self::resume`], or one that checkpointed,
/// belongs to a resumable upload whose stored checkpoint names the multipart ID: dropping it
/// keeps the parts for the next chunk, and the upload-expiry job aborts them if none comes.
pub struct StagingWriter {
    guard: MultipartGuard,
    parts: Vec<CompletedPart>,
    encryptor: Encryptor,
    hasher: ResumableSha256,
    /// Ciphertext not uploaded yet.
    pending: Vec<u8>,
    uploaded: u64,
    min_part: usize,
    peak_pending: usize,
}

impl std::fmt::Debug for StagingWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StagingWriter")
            .field("key", &self.guard.key)
            .field("parts", &self.parts.len())
            .field("plaintext_len", &self.hasher.len())
            .finish_non_exhaustive()
    }
}

impl StagingWriter {
    /// Starts a new blob under `key` (see [`super::naming::staging_key`]).
    pub async fn start(
        store: Arc<dyn BlobStore>,
        key: String,
        dek: &Dek,
        header: Header,
    ) -> Result<Self, AppError> {
        let id = store.create_multipart(&key).await?;
        let mut pending = Vec::with_capacity(buffer_capacity(&header));
        pending.extend_from_slice(&header.encode());
        Ok(Self {
            guard: MultipartGuard {
                store,
                key,
                id,
                armed: true,
            },
            parts: Vec::new(),
            pending,
            encryptor: Encryptor::new(dek, header),
            hasher: ResumableSha256::new(),
            uploaded: 0,
            min_part: MIN_PART_SIZE,
            peak_pending: 0,
        })
    }

    /// Continues the blob a previous writer checkpointed. Fails with `offset_mismatch` if the
    /// checkpoint is inconsistent and `integrity` if `dek` is not the blob's key.
    pub fn resume(
        store: Arc<dyn BlobStore>,
        key: String,
        checkpoint: StagingCheckpoint,
        dek: &Dek,
    ) -> Result<Self, AppError> {
        let StagingCheckpoint {
            multipart,
            parts,
            encryptor,
            hash,
            plaintext_len,
        } = checkpoint;
        let state = EncryptorState::from_bytes(&encryptor).map_err(crypto_err)?;
        let uploaded = state.ciphertext_offset();
        let pending = Vec::with_capacity(buffer_capacity(state.header()));
        let encryptor = Encryptor::resume(dek, state, plaintext_len).map_err(resume_err)?;
        let hasher = ResumableSha256::resume(&hash, plaintext_len).map_err(crypto_err)?;
        Ok(Self {
            guard: MultipartGuard {
                store,
                key,
                id: multipart,
                armed: false,
            },
            parts,
            encryptor,
            hasher,
            pending,
            uploaded,
            min_part: MIN_PART_SIZE,
            peak_pending: 0,
        })
    }

    /// Uses smaller parts (tests with a store that has no minimum).
    #[cfg(test)]
    pub(crate) fn with_min_part_size(mut self, min_part: usize) -> Self {
        self.min_part = min_part;
        self
    }

    /// The staging key.
    pub fn key(&self) -> &str {
        &self.guard.key
    }

    /// Plaintext bytes written so far, across resumes.
    pub fn plaintext_len(&self) -> u64 {
        self.hasher.len()
    }

    /// Most ciphertext this writer held in memory at once.
    pub fn peak_buffered(&self) -> usize {
        self.peak_pending
    }

    /// Encrypts `plaintext` and uploads every part that fills.
    pub async fn write(&mut self, plaintext: &[u8]) -> Result<(), AppError> {
        self.hasher.update(plaintext);
        let segment = self.encryptor.header().segment_size() as usize;
        for piece in plaintext.chunks(segment) {
            self.encryptor
                .update(piece, &mut self.pending)
                .map_err(crypto_err)?;
            self.peak_pending = self.peak_pending.max(self.pending.len());
            self.flush_full_parts().await?;
        }
        Ok(())
    }

    /// Writes all of `body`. Fails with `payload_too_large` as soon as more than `max_len`
    /// bytes arrive. Returns the number of bytes written.
    pub async fn write_stream(
        &mut self,
        mut body: ByteStream,
        max_len: u64,
    ) -> Result<u64, AppError> {
        let mut written = 0u64;
        while let Some(chunk) = body.next().await {
            let chunk = chunk?;
            written += chunk.len() as u64;
            if written > max_len {
                return Err(AppError::new(
                    ErrorCode::PayloadTooLarge,
                    "the content is larger than allowed",
                ));
            }
            self.write(&chunk).await?;
        }
        Ok(written)
    }

    /// Stops at a chunk boundary: uploads what is buffered and returns the state to resume
    /// from. Only possible on a segment boundary, and the buffered ciphertext must make a full
    /// part (tus chunks are multiples of 5 MiB, decision A7).
    ///
    /// Resume a checkpoint at most once per distinct plaintext (nonce safety, see
    /// `docs/encryption.md`): persist it atomically with the upload's offset.
    pub async fn checkpoint(mut self) -> Result<StagingCheckpoint, AppError> {
        let encryptor = self.encryptor.checkpoint().map_err(crypto_err)?;
        let hash = self.hasher.checkpoint().map_err(crypto_err)?;
        if self.pending.len() < self.min_part {
            return Err(AppError::invalid(
                "a chunk that does not end the upload must fill a whole part",
            ));
        }
        let rest = mem::take(&mut self.pending);
        self.upload_part(rest).await?;
        // From here on the caller's stored checkpoint names the multipart upload.
        self.guard.armed = false;
        Ok(StagingCheckpoint {
            multipart: self.guard.id.clone(),
            parts: mem::take(&mut self.parts),
            encryptor: encryptor.to_bytes(),
            hash,
            plaintext_len: self.hasher.len(),
        })
    }

    /// Ends the blob: emits the final segment, uploads the last part and completes the
    /// multipart upload, which makes the object visible under the staging key. If that fails,
    /// a writer that owns its multipart upload (see the type docs) aborts it.
    pub async fn finish(self) -> Result<StagedBlob, AppError> {
        let owned = self.guard.armed;
        let store = self.guard.store.clone();
        let staged = self.finish_parts().await?;
        match complete_parts(&*store, &staged).await {
            Ok(()) => Ok(staged.blob),
            Err(err) => {
                if owned {
                    // The original error matters more than a failed cleanup.
                    let _ = store
                        .abort_multipart(&staged.blob.key, &staged.multipart)
                        .await;
                }
                Err(err)
            }
        }
    }

    /// Ends the blob like [`Self::finish`] but leaves the multipart upload open: every part is
    /// uploaded and [`complete_parts`] makes the object visible. A resumable upload persists
    /// the result first, so a failure between the two steps can be retried. From here on the
    /// caller owns the multipart upload; if this fails, a writer that owned it aborts it.
    pub async fn finish_parts(self) -> Result<StagedParts, AppError> {
        let Self {
            mut guard,
            mut parts,
            encryptor,
            hasher,
            pending,
            uploaded,
            ..
        } = self;
        let segment_size = encryptor.header().segment_size();
        match upload_last(&guard, &mut parts, encryptor, pending).await {
            Ok(last_part) => {
                guard.armed = false;
                Ok(StagedParts {
                    blob: StagedBlob {
                        key: mem::take(&mut guard.key),
                        plaintext_len: hasher.len(),
                        hash: hasher.finalize(),
                        ciphertext_len: uploaded + last_part,
                        segment_size,
                    },
                    multipart: guard.id.clone(),
                    parts,
                })
            }
            Err(err) if guard.armed => {
                // The original error matters more than a failed cleanup.
                let _ = guard.abort().await;
                Err(err)
            }
            Err(err) => Err(err),
        }
    }

    /// Abandons the blob and releases its parts.
    pub async fn abort(self) -> Result<(), AppError> {
        self.guard.abort().await
    }

    /// Uploads all but the last `min_part` buffered bytes once twice that much is buffered,
    /// so a checkpoint always leaves a full part behind. The buffer keeps its capacity, so it
    /// never reallocates.
    async fn flush_full_parts(&mut self) -> Result<(), AppError> {
        if self.pending.len() < 2 * self.min_part {
            return Ok(());
        }
        let len = self.pending.len() - self.min_part;
        let part = self.pending[..len].to_vec();
        self.pending.drain(..len);
        self.upload_part(part).await
    }

    async fn upload_part(&mut self, bytes: Vec<u8>) -> Result<(), AppError> {
        self.uploaded += bytes.len() as u64;
        let guard = &self.guard;
        let part = upload(
            &*guard.store,
            &guard.key,
            &guard.id,
            self.parts.len(),
            bytes,
        )
        .await?;
        self.parts.push(part);
        Ok(())
    }
}

/// Emits the final segment and uploads it as the last part. Returns the part's size.
async fn upload_last(
    guard: &MultipartGuard,
    parts: &mut Vec<CompletedPart>,
    encryptor: Encryptor,
    mut last: Vec<u8>,
) -> Result<u64, AppError> {
    encryptor.finish(&mut last).map_err(crypto_err)?;
    let len = last.len() as u64;
    parts.push(upload(&*guard.store, &guard.key, &guard.id, parts.len(), last).await?);
    Ok(len)
}

/// Completes the multipart upload of `staged`. Safe to retry: when the store no longer
/// knows the multipart upload but holds an object of the staged size, an earlier try
/// completed it.
pub async fn complete_parts(store: &dyn BlobStore, staged: &StagedParts) -> Result<(), AppError> {
    let key = &staged.blob.key;
    let completed = store
        .complete_multipart(key, &staged.multipart, staged.parts.clone())
        .await;
    match completed {
        Ok(()) => Ok(()),
        Err(BlobError::UploadNotFound) => match store.head(key).await {
            Ok(info) if info.size == staged.blob.ciphertext_len => Ok(()),
            _ => Err(BlobError::UploadNotFound.into()),
        },
        Err(err) => Err(err.into()),
    }
}

/// Largest the ciphertext buffer gets: just under two parts, plus one sealed segment and the
/// header.
fn buffer_capacity(header: &Header) -> usize {
    2 * MIN_PART_SIZE + header.segment_size() as usize + TAG_LEN + MAX_HEADER_LEN
}

async fn upload(
    store: &dyn BlobStore,
    key: &str,
    multipart: &MultipartId,
    done: usize,
    bytes: Vec<u8>,
) -> Result<CompletedPart, AppError> {
    let number = u16::try_from(done + 1)
        .map_err(|_| AppError::new(ErrorCode::PayloadTooLarge, "too many parts"))?;
    let len = bytes.len() as u64;
    let body: ByteStream = Box::pin(futures::stream::iter([Ok(Bytes::from(bytes))]));
    Ok(store.upload_part(key, multipart, number, body, len).await?)
}

/// A wrong DEK on resume is an integrity failure; an offset mismatch keeps its own code.
fn resume_err(err: rustdrive_crypto::CryptoError) -> AppError {
    match err {
        rustdrive_crypto::CryptoError::KeyMismatch => {
            crypto_err(rustdrive_crypto::CryptoError::Integrity)
        }
        other => crypto_err(other),
    }
}

/// Encrypts all of `body` to a new staging object. The multipart upload is aborted if anything
/// fails or the returned future is dropped before it completes.
pub async fn encrypt_to_staging(
    store: Arc<dyn BlobStore>,
    key: String,
    dek: &Dek,
    header: Header,
    body: ByteStream,
    max_len: u64,
) -> Result<StagedBlob, AppError> {
    let mut writer = StagingWriter::start(store, key, dek, header).await?;
    match writer.write_stream(body, max_len).await {
        Ok(_) => writer.finish().await,
        Err(err) => {
            // The original error matters more than a failed cleanup.
            let _ = writer.abort().await;
            Err(err)
        }
    }
}

/// Largest object one server-side copy may move: S3 rejects a single `CopyObject` above 5 GiB.
pub const MAX_SINGLE_COPY: u64 = 5 << 30;
/// Part size of a promotion above [`MAX_SINGLE_COPY`], grown when needed to stay within the
/// S3 limit of 10 000 parts.
const COPY_PART_LEN: u64 = 256 << 20;
const MAX_PARTS: u64 = 10_000;

/// Makes the staged object the blob object `blob_key` and removes the staging object.
///
/// Up to [`MAX_SINGLE_COPY`] this is one server-side copy (no bytes through this node). A
/// larger object is streamed range by range into a multipart upload at `blob_key`, with memory
/// bounded by the store's streaming, since the port has no ranged copy.
pub async fn promote_staged(
    store: &dyn BlobStore,
    staged: &StagedBlob,
    blob_key: &str,
) -> Result<(), AppError> {
    promote_with(store, staged, blob_key, MAX_SINGLE_COPY, COPY_PART_LEN).await
}

/// Copies the staged object to the blob object `blob_key` like [`promote_staged`], but keeps
/// the staging object: a commit that may still roll back copies first and discards staging
/// only once its transaction committed, so a retry finds the staged content again.
pub async fn copy_staged(
    store: &dyn BlobStore,
    staged: &StagedBlob,
    blob_key: &str,
) -> Result<(), AppError> {
    copy_with(store, staged, blob_key, MAX_SINGLE_COPY, COPY_PART_LEN).await
}

/// [`promote_staged`] with explicit limits, so tests can cross them with small objects.
pub(super) async fn promote_with(
    store: &dyn BlobStore,
    staged: &StagedBlob,
    blob_key: &str,
    single_copy_max: u64,
    min_part_len: u64,
) -> Result<(), AppError> {
    copy_with(store, staged, blob_key, single_copy_max, min_part_len).await?;
    Ok(store.delete(&staged.key).await?)
}

async fn copy_with(
    store: &dyn BlobStore,
    staged: &StagedBlob,
    blob_key: &str,
    single_copy_max: u64,
    min_part_len: u64,
) -> Result<(), AppError> {
    let len = staged.ciphertext_len;
    if len <= single_copy_max {
        store.copy(&staged.key, blob_key).await?;
    } else {
        let part_len = min_part_len.max(len.div_ceil(MAX_PARTS));
        copy_in_parts(store, &staged.key, blob_key, len, part_len).await?;
    }
    Ok(())
}

/// Copies `len` bytes of `from` to `to` as a multipart upload, aborting it on failure.
async fn copy_in_parts(
    store: &dyn BlobStore,
    from: &str,
    to: &str,
    len: u64,
    part_len: u64,
) -> Result<(), AppError> {
    let id = store.create_multipart(to).await?;
    match copy_parts(store, from, to, &id, len, part_len).await {
        Ok(parts) => Ok(store.complete_multipart(to, &id, parts).await?),
        Err(err) => {
            // The original error matters more than a failed cleanup.
            let _ = store.abort_multipart(to, &id).await;
            Err(err)
        }
    }
}

async fn copy_parts(
    store: &dyn BlobStore,
    from: &str,
    to: &str,
    id: &MultipartId,
    len: u64,
    part_len: u64,
) -> Result<Vec<CompletedPart>, AppError> {
    let mut parts = Vec::new();
    let mut start = 0;
    while start < len {
        let end = len.min(start + part_len);
        let range =
            ByteRange::new(start, end - 1).ok_or_else(|| AppError::internal("empty copy part"))?;
        let body = store.get_range(from, range).await?;
        let number = u16::try_from(parts.len() + 1)
            .map_err(|_| AppError::new(ErrorCode::PayloadTooLarge, "too many parts"))?;
        parts.push(store.upload_part(to, id, number, body, end - start).await?);
        start = end;
    }
    Ok(parts)
}

/// Removes a staged object that is not needed (the locator already exists).
pub async fn discard_staged(store: &dyn BlobStore, staging_key: &str) -> Result<(), AppError> {
    Ok(store.delete(staging_key).await?)
}
