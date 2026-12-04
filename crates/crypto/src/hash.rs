//! SHA-256 whose state can be saved between tus chunks and restored on another node.
//!
//! Serialization uses the `SerializableState` support in `sha2`. A checkpoint is
//! only allowed on a 64-byte block boundary, so the saved state never contains plaintext
//! (tus chunks are multiples of 5 MiB, which is always block aligned).
//!
//! The checkpoint is `version ‖ sha2 state`. The number of bytes hashed is not stored
//! separately: it is read back from the block counter inside the `sha2` state, so the two
//! can never disagree.

use std::ops::Range;

use sha2::Digest;
use sha2::Sha256;
use sha2::digest::common::hazmat::{SerializableState, SerializedState};

use crate::error::CryptoError;
use crate::keys::ContentHash;

const BLOCK_LEN: u64 = 64;
const STATE_VERSION: u8 = 1;

/// Layout of `sha2` 0.11's serialized SHA-256 state: eight state words, the number of
/// compressed blocks (u64 little endian), then the block buffer (fill level, then data).
/// Pinned by the `state_layout_matches_sha2` test.
const BLOCK_COUNT: Range<usize> = 32..40;
const BUFFER_POS: usize = 40;

/// Incremental SHA-256 with a serializable, plaintext-free checkpoint.
#[derive(Debug, Clone, Default)]
pub struct ResumableSha256 {
    hasher: Sha256,
    len: u64,
}

impl ResumableSha256 {
    /// Starts an empty hash.
    pub fn new() -> Self {
        Self::default()
    }

    /// Absorbs `data`.
    pub fn update(&mut self, data: &[u8]) {
        self.hasher.update(data);
        self.len += data.len() as u64;
    }

    /// Bytes absorbed so far.
    pub const fn len(&self) -> u64 {
        self.len
    }

    /// Whether nothing has been absorbed.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Completes the hash.
    pub fn finalize(self) -> ContentHash {
        ContentHash::from_bytes(self.hasher.finalize().into())
    }

    /// Serializes the state; fails unless the length is a multiple of 64 bytes.
    pub fn checkpoint(&self) -> Result<Vec<u8>, CryptoError> {
        let buffered = self.len % BLOCK_LEN;
        if buffered != 0 {
            return Err(CryptoError::UnalignedCheckpoint {
                buffered: buffered as usize,
            });
        }
        let mut out = vec![STATE_VERSION];
        out.extend_from_slice(&self.hasher.serialize());
        Ok(out)
    }

    /// Restores a checkpoint. `offset` is the number of bytes the caller has committed and
    /// must match the length recorded in the `sha2` state.
    pub fn resume(state: &[u8], offset: u64) -> Result<Self, CryptoError> {
        let [STATE_VERSION, serialized @ ..] = state else {
            return Err(CryptoError::MalformedState);
        };
        let serialized = SerializedState::<Sha256>::try_from(serialized)
            .map_err(|_| CryptoError::MalformedState)?;
        let hasher = Sha256::deserialize(&serialized).map_err(|_| CryptoError::MalformedState)?;
        let len = hashed_len(&serialized)?;
        if len != offset {
            return Err(CryptoError::OffsetMismatch {
                expected: len,
                actual: offset,
            });
        }
        Ok(Self { hasher, len })
    }
}

/// Bytes hashed according to a serialized `sha2` state, which must hold no buffered data.
fn hashed_len(serialized: &[u8]) -> Result<u64, CryptoError> {
    if serialized.get(BUFFER_POS) != Some(&0) {
        return Err(CryptoError::MalformedState);
    }
    let blocks = serialized
        .get(BLOCK_COUNT)
        .and_then(|bytes| <[u8; 8]>::try_from(bytes).ok())
        .ok_or(CryptoError::MalformedState)?;
    u64::from_le_bytes(blocks)
        .checked_mul(BLOCK_LEN)
        .ok_or(CryptoError::MalformedState)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(n: usize) -> Vec<u8> {
        (0..n)
            .map(|i| u8::try_from(i * 31 % 251).unwrap())
            .collect()
    }

    #[test]
    fn resumed_hash_equals_one_shot_hash() {
        let input = data(64 * 10 + 17);
        let mut first = ResumableSha256::new();
        first.update(&input[..64 * 3]);
        first.update(&input[64 * 3..64 * 6]);
        let state = first.checkpoint().unwrap();

        let mut second = ResumableSha256::resume(&state, 64 * 6).unwrap();
        second.update(&input[64 * 6..]);
        assert_eq!(second.len(), input.len() as u64);
        assert_eq!(second.finalize(), ContentHash::of(&input));
    }

    #[test]
    fn empty_hash_checkpoints() {
        let state = ResumableSha256::new().checkpoint().unwrap();
        let hash = ResumableSha256::resume(&state, 0).unwrap().finalize();
        assert_eq!(
            hex::encode(hash.as_bytes()),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn unaligned_checkpoint_is_rejected() {
        let mut hasher = ResumableSha256::new();
        hasher.update(&data(65));
        assert_eq!(
            hasher.checkpoint(),
            Err(CryptoError::UnalignedCheckpoint { buffered: 1 })
        );
    }

    #[test]
    fn resume_checks_offset_and_shape() {
        let mut hasher = ResumableSha256::new();
        hasher.update(&data(128));
        let state = hasher.checkpoint().unwrap();
        assert_eq!(
            ResumableSha256::resume(&state, 64).unwrap_err(),
            CryptoError::OffsetMismatch {
                expected: 128,
                actual: 64
            }
        );
        assert!(ResumableSha256::resume(&state[..state.len() - 1], 128).is_err());
        assert!(ResumableSha256::resume(&[], 0).is_err());
        let mut bad_version = state.clone();
        bad_version[0] = 9;
        assert!(ResumableSha256::resume(&bad_version, 128).is_err());
    }

    #[test]
    fn state_layout_matches_sha2() {
        for blocks in [0u64, 1, 2, 1000] {
            let mut hasher = ResumableSha256::new();
            hasher.update(&data(usize::try_from(blocks * 64).unwrap()));
            let state = hasher.checkpoint().unwrap();
            assert_eq!(hashed_len(&state[1..]), Ok(blocks * 64));
        }
    }

    /// Regression: the length used to be a separate field that `resume` trusted, so an
    /// edited length resumed at the wrong offset and produced a wrong digest.
    #[test]
    fn length_comes_from_the_sha2_state() {
        let mut hasher = ResumableSha256::new();
        hasher.update(&data(128));
        let mut state = hasher.checkpoint().unwrap();
        // Rewrite the block counter from 2 to 1: the state now claims 64 bytes.
        state[1 + BLOCK_COUNT.start] = 1;
        assert_eq!(
            ResumableSha256::resume(&state, 128).unwrap_err(),
            CryptoError::OffsetMismatch {
                expected: 64,
                actual: 128
            }
        );
    }

    #[test]
    fn state_with_buffered_bytes_is_rejected() {
        let mut state = ResumableSha256::new().checkpoint().unwrap();
        state[1 + BUFFER_POS] = 1;
        state[2 + BUFFER_POS] = 0xaa;
        assert_eq!(
            ResumableSha256::resume(&state, 0).unwrap_err(),
            CryptoError::MalformedState
        );
    }
}
