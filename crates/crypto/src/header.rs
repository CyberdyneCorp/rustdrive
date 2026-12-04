//! The blob header: the first bytes of every encrypted blob.
//!
//! ```text
//! offset  size  field
//! 0       4     magic "RDBL"
//! 4       1     format version (1)
//! 5       1     cipher id (1 = XChaCha20-Poly1305, 2 = AES-256-GCM)
//! 6       4     KEK version at write time (u32, big endian, informational)
//! 10      4     plaintext segment size (u32, big endian)
//! 14      n     nonce prefix (n = nonce length - 5: 19 or 7 bytes)
//! ```

use crate::cipher::CipherKind;
use crate::error::CryptoError;
use crate::keys::fill_random;

/// Magic bytes that open every blob.
pub const MAGIC: [u8; 4] = *b"RDBL";
/// The only format version this build writes and reads.
pub const FORMAT_VERSION: u8 = 1;
/// Default plaintext segment size: 1 MiB.
pub const DEFAULT_SEGMENT_SIZE: u32 = 1 << 20;
/// Smallest accepted segment size (used by tests to keep blobs small).
pub const MIN_SEGMENT_SIZE: u32 = 16;
/// Largest accepted segment size.
pub const MAX_SEGMENT_SIZE: u32 = 16 << 20;
/// Bytes of the nonce taken by the segment counter (4) and the last-segment flag (1).
pub(crate) const NONCE_SUFFIX_LEN: usize = 5;

const FIXED_LEN: usize = 14;
/// Longest possible encoded header, enough to decode any header.
pub const MAX_HEADER_LEN: usize = FIXED_LEN + 24 - NONCE_SUFFIX_LEN;

/// Decoded blob header. It is authenticated as associated data of every segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    cipher: CipherKind,
    key_version: u32,
    segment_size: u32,
    nonce_prefix: Vec<u8>,
}

impl Header {
    /// A header for a new blob with a random nonce prefix and 1 MiB segments.
    pub fn generate(cipher: CipherKind, key_version: u32) -> Result<Self, CryptoError> {
        let mut nonce_prefix = vec![0u8; prefix_len(cipher)];
        fill_random(&mut nonce_prefix)?;
        Ok(Self {
            cipher,
            key_version,
            segment_size: DEFAULT_SEGMENT_SIZE,
            nonce_prefix,
        })
    }

    /// The same header with another segment size (tests and future formats).
    pub fn with_segment_size(mut self, segment_size: u32) -> Result<Self, CryptoError> {
        check_segment_size(segment_size)?;
        self.segment_size = segment_size;
        Ok(self)
    }

    /// The AEAD protecting the segments.
    pub const fn cipher(&self) -> CipherKind {
        self.cipher
    }

    /// Version of the tenant KEK that wrapped this blob's DEK when it was written.
    ///
    /// Informational only: rotation re-wraps the DEK without rewriting the blob, so this can
    /// be stale. Select the unwrap KEK from the version stored with the wrapped DEK.
    pub const fn key_version(&self) -> u32 {
        self.key_version
    }

    /// Plaintext bytes per segment (the last segment is shorter).
    pub const fn segment_size(&self) -> u32 {
        self.segment_size
    }

    /// Random per-blob nonce prefix.
    pub fn nonce_prefix(&self) -> &[u8] {
        &self.nonce_prefix
    }

    /// Length of the encoded header in bytes.
    pub fn encoded_len(&self) -> usize {
        FIXED_LEN + self.nonce_prefix.len()
    }

    /// Encodes the header.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.encoded_len());
        out.extend_from_slice(&MAGIC);
        out.push(FORMAT_VERSION);
        out.push(self.cipher.id());
        out.extend_from_slice(&self.key_version.to_be_bytes());
        out.extend_from_slice(&self.segment_size.to_be_bytes());
        out.extend_from_slice(&self.nonce_prefix);
        out
    }

    /// Decodes a header from the start of `bytes`; trailing bytes are ignored.
    ///
    /// Reading [`MAX_HEADER_LEN`] bytes (or the whole blob if shorter) is always enough.
    pub fn decode(bytes: &[u8]) -> Result<Self, CryptoError> {
        let fixed = bytes
            .get(..FIXED_LEN)
            .ok_or(CryptoError::MalformedHeader("too short"))?;
        if fixed[..4] != MAGIC {
            return Err(CryptoError::MalformedHeader("bad magic"));
        }
        if fixed[4] != FORMAT_VERSION {
            return Err(CryptoError::UnsupportedVersion(fixed[4]));
        }
        let cipher = CipherKind::from_id(fixed[5])?;
        let segment_size = be_u32(&fixed[10..14]);
        check_segment_size(segment_size)?;
        let nonce_prefix = bytes
            .get(FIXED_LEN..FIXED_LEN + prefix_len(cipher))
            .ok_or(CryptoError::MalformedHeader("truncated nonce prefix"))?
            .to_vec();
        Ok(Self {
            cipher,
            key_version: be_u32(&fixed[6..10]),
            segment_size,
            nonce_prefix,
        })
    }

    /// Nonce of segment `index`: `prefix ‖ u32 BE index ‖ last flag`.
    pub(crate) fn segment_nonce(&self, index: u32, last: bool) -> Vec<u8> {
        let mut nonce = Vec::with_capacity(self.cipher.nonce_len());
        nonce.extend_from_slice(&self.nonce_prefix);
        nonce.extend_from_slice(&index.to_be_bytes());
        nonce.push(u8::from(last));
        nonce
    }
}

const fn prefix_len(cipher: CipherKind) -> usize {
    cipher.nonce_len() - NONCE_SUFFIX_LEN
}

fn check_segment_size(size: u32) -> Result<(), CryptoError> {
    if (MIN_SEGMENT_SIZE..=MAX_SEGMENT_SIZE).contains(&size) {
        Ok(())
    } else {
        Err(CryptoError::InvalidSegmentSize(size))
    }
}

fn be_u32(bytes: &[u8]) -> u32 {
    u32::from_be_bytes(bytes.try_into().expect("caller passes four bytes"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_decode_round_trip_for_both_ciphers() {
        for cipher in [CipherKind::XChaCha20Poly1305, CipherKind::Aes256Gcm] {
            let header = Header::generate(cipher, 7).unwrap();
            let bytes = header.encode();
            assert_eq!(bytes.len(), header.encoded_len());
            assert_eq!(header.nonce_prefix().len() + 5, cipher.nonce_len());
            assert_eq!(Header::decode(&bytes).unwrap(), header);
            assert_eq!(header.segment_nonce(3, true).len(), cipher.nonce_len());
        }
    }

    #[test]
    fn decode_ignores_trailing_bytes() {
        let header = Header::generate(CipherKind::Aes256Gcm, 1).unwrap();
        let mut bytes = header.encode();
        bytes.extend_from_slice(b"segment data");
        assert_eq!(Header::decode(&bytes).unwrap(), header);
    }

    #[test]
    fn decode_rejects_malformed_headers() {
        let good = Header::generate(CipherKind::XChaCha20Poly1305, 1)
            .unwrap()
            .encode();
        let mutate = |at: usize, value: u8| {
            let mut bytes = good.clone();
            bytes[at] = value;
            Header::decode(&bytes).unwrap_err()
        };
        assert_eq!(mutate(0, b'X'), CryptoError::MalformedHeader("bad magic"));
        assert_eq!(mutate(4, 2), CryptoError::UnsupportedVersion(2));
        assert_eq!(mutate(5, 0), CryptoError::UnknownCipher(0));
        assert_eq!(
            mutate(10, 0xFF),
            CryptoError::InvalidSegmentSize(0xFF10_0000)
        );
        assert!(Header::decode(&good[..good.len() - 1]).is_err());
        assert!(Header::decode(&good[..3]).is_err());
    }

    #[test]
    fn segment_size_bounds_are_enforced() {
        let header = Header::generate(CipherKind::XChaCha20Poly1305, 1).unwrap();
        assert!(
            header
                .clone()
                .with_segment_size(MIN_SEGMENT_SIZE - 1)
                .is_err()
        );
        assert!(
            header
                .clone()
                .with_segment_size(MAX_SEGMENT_SIZE + 1)
                .is_err()
        );
        assert_eq!(header.with_segment_size(64).unwrap().segment_size(), 64);
    }

    #[test]
    fn segment_nonce_layout() {
        let header = Header::decode(&EXAMPLE).unwrap();
        let nonce = header.segment_nonce(0x0102_0304, true);
        assert_eq!(&nonce[..7], header.nonce_prefix());
        assert_eq!(&nonce[7..], &[1, 2, 3, 4, 1]);
    }

    const EXAMPLE: [u8; 21] = [
        b'R', b'D', b'B', b'L', 1, 2, 0, 0, 0, 3, 0, 0x10, 0, 0, 0xA0, 0xA1, 0xA2, 0xA3, 0xA4,
        0xA5, 0xA6,
    ];
}
