//! Content small enough to hold whole in memory: a thumbnail, at most 256 KiB (thumbnails TH7).
//! It is encrypted in memory and stored with one `put`, without the staging step that content
//! whose hash is unknown until its end needs, and read back whole.

use bytes::{Bytes, BytesMut};
use futures::StreamExt;
use rustdrive_domain::{Blob, BlobId, BlobState, Timestamp};

use super::{Dek, Header, WriteKeys, crypto_err, read_range};
use crate::error::AppError;
use crate::ports::BlobStore;

/// `plaintext` as a stored object: the header, then every segment.
pub fn seal(dek: &Dek, header: Header, plaintext: &[u8]) -> Result<Vec<u8>, AppError> {
    rustdrive_crypto::encrypt(dek, header, plaintext).map_err(crypto_err)
}

/// A new blob of `size` plaintext bytes sealed with `dek` under `header`, at `object_key`: a
/// random key and no locator, so it never dedups (confidential), and no reference yet.
pub fn small_blob(
    keys: &WriteKeys,
    (id, object_key): (BlobId, String),
    header: &Header,
    wrapped_dek: Vec<u8>,
    size: u64,
    at: Timestamp,
) -> Blob {
    Blob {
        id,
        tenant: keys.tenant(),
        locator: None,
        object_key,
        size,
        refcount: 0,
        wrapped_dek: Some(wrapped_dek),
        kek_version: keys.kek_version(),
        cipher: keys.cipher(),
        segment_size: header.segment_size(),
        confidential: true,
        state: BlobState::Active,
        created_at: at,
    }
}

/// All of `blob`'s plaintext, verified; `integrity` past `max` bytes.
pub async fn read_whole(
    store: &dyn BlobStore,
    blob: &Blob,
    dek: &Dek,
    max: u64,
) -> Result<Bytes, AppError> {
    if blob.size > max {
        return Err(AppError::internal(
            "the stored content is larger than expected",
        ));
    }
    let mut plain = read_range(store, blob, dek, 0..blob.size).await?;
    let mut out = BytesMut::with_capacity(usize::try_from(blob.size).unwrap_or_default());
    while let Some(chunk) = plain.next().await {
        out.extend_from_slice(&chunk?);
    }
    Ok(out.freeze())
}
