//! Encrypt to staging: plaintext → segmented AEAD → a multipart upload in the blob store.
//!
//! Memory stays bounded whatever the content size: the encryptor holds at most one segment
//! of plaintext and the writer one preallocated buffer of just under two parts of ciphertext
//! (about 11 MiB with the 5 MiB S3 minimum part), plus the part being uploaded. A writer can be checkpointed at a segment boundary and resumed on another
//! node, which is how tus chunks continue one blob.

use std::mem;

use bytes::Bytes;
use futures::StreamExt;
use rustdrive_crypto::{
    ContentHash, Dek, Encryptor, EncryptorState, Header, MAX_HEADER_LEN, ResumableSha256, TAG_LEN,
};
use rustdrive_domain::CHUNK_MULTIPLE;

use super::crypto_err;
use crate::error::{AppError, ErrorCode};
use crate::ports::BlobStore;
use crate::ports::blob_store::{ByteStream, CompletedPart, UploadId as MultipartId};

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

/// Streams plaintext into an encrypted multipart upload under one staging key.
///
/// Call [`Self::finish`] to complete the object, [`Self::checkpoint`] to stop at a chunk
/// boundary, or [`Self::abort`] to release the parts. Dropping a writer leaves its parts for
/// the upload-expiry job to abort.
pub struct StagingWriter<'a> {
    store: &'a dyn BlobStore,
    key: String,
    multipart: MultipartId,
    parts: Vec<CompletedPart>,
    encryptor: Encryptor,
    hasher: ResumableSha256,
    /// Ciphertext not uploaded yet.
    pending: Vec<u8>,
    uploaded: u64,
    min_part: usize,
    peak_pending: usize,
}

impl std::fmt::Debug for StagingWriter<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StagingWriter")
            .field("key", &self.key)
            .field("parts", &self.parts.len())
            .field("plaintext_len", &self.hasher.len())
            .finish_non_exhaustive()
    }
}

impl<'a> StagingWriter<'a> {
    /// Starts a new blob under `key` (see [`super::naming::staging_key`]).
    pub async fn start(
        store: &'a dyn BlobStore,
        key: String,
        dek: &Dek,
        header: Header,
    ) -> Result<Self, AppError> {
        let multipart = store.create_multipart(&key).await?;
        let mut pending = Vec::with_capacity(buffer_capacity(&header));
        pending.extend_from_slice(&header.encode());
        Ok(Self {
            store,
            key,
            multipart,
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
        store: &'a dyn BlobStore,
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
            store,
            key,
            multipart,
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
        &self.key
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
        Ok(StagingCheckpoint {
            multipart: self.multipart,
            parts: self.parts,
            encryptor: encryptor.to_bytes(),
            hash,
            plaintext_len: self.hasher.len(),
        })
    }

    /// Ends the blob: emits the final segment, uploads the last part and completes the
    /// multipart upload, which makes the object visible under the staging key.
    pub async fn finish(self) -> Result<StagedBlob, AppError> {
        let Self {
            store,
            key,
            multipart,
            mut parts,
            encryptor,
            hasher,
            mut pending,
            mut uploaded,
            ..
        } = self;
        let segment_size = encryptor.header().segment_size();
        encryptor.finish(&mut pending).map_err(crypto_err)?;
        uploaded += pending.len() as u64;
        parts.push(upload(store, &key, &multipart, parts.len(), pending).await?);
        store.complete_multipart(&key, &multipart, parts).await?;
        Ok(StagedBlob {
            key,
            plaintext_len: hasher.len(),
            hash: hasher.finalize(),
            ciphertext_len: uploaded,
            segment_size,
        })
    }

    /// Abandons the blob and releases its parts.
    pub async fn abort(self) -> Result<(), AppError> {
        Ok(self
            .store
            .abort_multipart(&self.key, &self.multipart)
            .await?)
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
        let part = upload(
            self.store,
            &self.key,
            &self.multipart,
            self.parts.len(),
            bytes,
        )
        .await?;
        self.parts.push(part);
        Ok(())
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

/// Encrypts all of `body` to a new staging object, aborting the multipart upload on failure.
pub async fn encrypt_to_staging(
    store: &dyn BlobStore,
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
            // The original error matters more than a failed cleanup; expiry retries the abort.
            let _ = writer.abort().await;
            Err(err)
        }
    }
}

/// Makes a staged object the blob object `blob_key` (server-side copy, no bytes through this
/// node) and removes the staging object.
pub async fn promote_staged(
    store: &dyn BlobStore,
    staging_key: &str,
    blob_key: &str,
) -> Result<(), AppError> {
    store.copy(staging_key, blob_key).await?;
    Ok(store.delete(staging_key).await?)
}

/// Removes a staged object that is not needed (the locator already exists).
pub async fn discard_staged(store: &dyn BlobStore, staging_key: &str) -> Result<(), AppError> {
    Ok(store.delete(staging_key).await?)
}
