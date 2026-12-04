//! The single error type of the crate.

use std::fmt;

/// Everything that can go wrong in this crate.
///
/// `Integrity` is deliberately coarse: a failed tag, a truncated or extended blob and
/// reordered segments all look the same to callers, who must treat the content as corrupt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CryptoError {
    /// Authentication failed, or the ciphertext was truncated, extended or reordered.
    Integrity,
    /// The blob header is malformed.
    MalformedHeader(&'static str),
    /// The header names a format version this build cannot read.
    UnsupportedVersion(u8),
    /// The header or wrapped key names an unknown cipher.
    UnknownCipher(u8),
    /// The segment size is outside the accepted bounds.
    InvalidSegmentSize(u32),
    /// A serialized encryptor or hash state is malformed.
    MalformedState,
    /// A checkpoint was requested while plaintext was buffered mid-segment (or mid-block).
    UnalignedCheckpoint {
        /// Plaintext bytes that would have had to be persisted.
        buffered: usize,
    },
    /// A resume was attempted at a plaintext offset other than the checkpoint's.
    OffsetMismatch {
        /// Offset recorded by the checkpoint.
        expected: u64,
        /// Offset the caller tried to resume at.
        actual: u64,
    },
    /// A resume was attempted with a DEK other than the one the checkpoint was taken with.
    KeyMismatch,
    /// The content would need more segments than the 32-bit counter allows.
    TooLarge,
    /// The requested plaintext range starts at or beyond the end of the content.
    RangeNotSatisfiable,
    /// The requested plaintext range is empty.
    EmptyRange,
    /// A wrapped key is malformed.
    MalformedWrappedKey,
    /// The operating system's random number generator failed.
    Random,
}

impl fmt::Display for CryptoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Integrity => f.write_str("ciphertext failed integrity checks"),
            Self::MalformedHeader(why) => write!(f, "malformed blob header: {why}"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported blob format version {v}"),
            Self::UnknownCipher(id) => write!(f, "unknown cipher id {id}"),
            Self::InvalidSegmentSize(n) => write!(f, "invalid segment size {n}"),
            Self::MalformedState => f.write_str("malformed serialized state"),
            Self::UnalignedCheckpoint { buffered } => {
                write!(
                    f,
                    "cannot checkpoint with {buffered} buffered plaintext bytes"
                )
            }
            Self::OffsetMismatch { expected, actual } => {
                write!(
                    f,
                    "resume offset {actual} does not match checkpoint offset {expected}"
                )
            }
            Self::KeyMismatch => f.write_str("checkpoint was taken with a different key"),
            Self::TooLarge => f.write_str("content exceeds the segment counter"),
            Self::RangeNotSatisfiable => f.write_str("range not satisfiable"),
            Self::EmptyRange => f.write_str("empty range"),
            Self::MalformedWrappedKey => f.write_str("malformed wrapped key"),
            Self::Random => f.write_str("random number generator failed"),
        }
    }
}

impl std::error::Error for CryptoError {}
