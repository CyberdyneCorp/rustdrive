//! SHA-256 whose state can be saved between tus chunks and restored on another node.
//!
//! Serialization uses the `SerializableState` support in `sha2`. A checkpoint is
//! only allowed on a 64-byte block boundary, so the saved state never contains plaintext
//! (tus chunks are multiples of 5 MiB, which is always block aligned).

use sha2::Digest;
use sha2::Sha256;
use sha2::digest::common::hazmat::{SerializableState, SerializedState};

use crate::error::CryptoError;
use crate::keys::ContentHash;

const BLOCK_LEN: u64 = 64;
const STATE_VERSION: u8 = 1;
/// `version ‖ bytes hashed (u64 BE) ‖ sha2 state`.
const HEADER_LEN: usize = 9;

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
        out.extend_from_slice(&self.len.to_be_bytes());
        out.extend_from_slice(&self.hasher.serialize());
        Ok(out)
    }

    /// Restores a checkpoint. `offset` is the number of bytes the caller has committed and
    /// must match the checkpoint.
    pub fn resume(state: &[u8], offset: u64) -> Result<Self, CryptoError> {
        let (head, serialized) = state
            .split_at_checked(HEADER_LEN)
            .ok_or(CryptoError::MalformedState)?;
        let (&[STATE_VERSION], len) = head.split_at(1) else {
            return Err(CryptoError::MalformedState);
        };
        let len = u64::from_be_bytes(len.try_into().map_err(|_| CryptoError::MalformedState)?);
        if len % BLOCK_LEN != 0 {
            return Err(CryptoError::MalformedState);
        }
        if len != offset {
            return Err(CryptoError::OffsetMismatch {
                expected: len,
                actual: offset,
            });
        }
        let serialized = SerializedState::<Sha256>::try_from(serialized)
            .map_err(|_| CryptoError::MalformedState)?;
        let hasher = Sha256::deserialize(&serialized).map_err(|_| CryptoError::MalformedState)?;
        Ok(Self { hasher, len })
    }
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
}
