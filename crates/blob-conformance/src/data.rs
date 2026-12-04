//! Deterministic test data, generated lazily so large objects never sit in memory.

use bytes::Bytes;
use futures::{StreamExt, stream};
use rustdrive_application::{BlobError, ByteStream};

const CHUNK: u64 = 64 * 1024;

/// The byte at absolute offset `pos` of the deterministic pattern.
fn byte_at(pos: u64) -> u8 {
    // splitmix64 of the 8-byte word index, then pick the byte within the word.
    let mut z = (pos / 8).wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    z.to_le_bytes()[usize::try_from(pos % 8).unwrap_or(0)]
}

/// `len` bytes of the pattern starting at `offset`, materialized. For small objects only.
pub fn pattern(offset: u64, len: u64) -> Vec<u8> {
    (offset..offset + len).map(byte_at).collect()
}

/// `len` bytes of the pattern starting at `offset`, as a lazily generated stream.
pub fn pattern_stream(offset: u64, len: u64) -> ByteStream {
    let chunks = stream::unfold(0u64, move |done| async move {
        if done >= len {
            return None;
        }
        let n = CHUNK.min(len - done);
        let chunk = Bytes::from(pattern(offset + done, n));
        Some((Ok::<_, BlobError>(chunk), done + n))
    });
    Box::pin(chunks)
}

/// A whole byte slice as a single-chunk stream.
pub fn once(bytes: Vec<u8>) -> ByteStream {
    Box::pin(stream::once(async move { Ok(Bytes::from(bytes)) }))
}

/// Reads a stream fully into memory. For small objects only.
pub async fn collect(mut body: ByteStream) -> Result<Vec<u8>, BlobError> {
    let mut out = Vec::new();
    while let Some(chunk) = body.next().await {
        out.extend_from_slice(&chunk?);
    }
    Ok(out)
}

/// Streams `body` and checks it equals the pattern from `offset`, without buffering it.
/// Returns the number of bytes read, or the first mismatching offset as an error.
pub async fn verify_pattern(mut body: ByteStream, offset: u64) -> Result<u64, String> {
    let mut pos = offset;
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        for b in &chunk {
            if *b != byte_at(pos) {
                return Err(format!("byte mismatch at offset {pos}"));
            }
            pos += 1;
        }
    }
    Ok(pos - offset)
}
