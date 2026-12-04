//! STREAM-style segmented encryption: streaming encrypt and decrypt, resumable encryption
//! and random-access segment decryption.

use zeroize::Zeroizing;

use crate::cipher::{Aead, TAG_LEN};
use crate::error::CryptoError;
use crate::header::Header;
use crate::keys::Dek;
use crate::layout::Layout;

/// A DEK bound to one blob header: seals and opens individual segments.
///
/// Every segment is authenticated with the encoded header as associated data and a nonce
/// that binds its index and whether it is the final segment.
pub struct SegmentCipher {
    aead: Aead,
    header: Header,
    aad: Vec<u8>,
}

impl std::fmt::Debug for SegmentCipher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SegmentCipher")
            .field("header", &self.header)
            .finish_non_exhaustive()
    }
}

impl SegmentCipher {
    /// Binds `dek` to `header`.
    pub fn new(dek: &Dek, header: Header) -> Self {
        Self {
            aead: Aead::new(header.cipher(), dek.expose_secret()),
            aad: header.encode(),
            header,
        }
    }

    /// The blob header.
    pub const fn header(&self) -> &Header {
        &self.header
    }

    /// The blob's layout.
    pub fn layout(&self) -> Layout {
        Layout::of(&self.header)
    }

    fn seal(
        &self,
        index: u64,
        last: bool,
        plaintext: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<(), CryptoError> {
        let nonce = self.header.segment_nonce(counter(index)?, last);
        let mut buf = Zeroizing::new(Vec::with_capacity(plaintext.len() + TAG_LEN));
        buf.extend_from_slice(plaintext);
        self.aead.seal(&nonce, &self.aad, &mut buf);
        out.extend_from_slice(&buf);
        Ok(())
    }

    /// Decrypts segment `index` on its own (random access).
    ///
    /// `last` must say whether this is the blob's final segment (see [`Layout::is_last`]); a
    /// wrong value, a wrong index or any modification fails with [`CryptoError::Integrity`].
    pub fn decrypt_segment(
        &self,
        index: u64,
        last: bool,
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        let full = self.full_segment_len();
        let valid_len = if last {
            ciphertext.len() < full
        } else {
            ciphertext.len() == full
        };
        if !valid_len || ciphertext.len() < TAG_LEN {
            return Err(CryptoError::Integrity);
        }
        let nonce = self.header.segment_nonce(counter(index)?, last);
        let mut buf = ciphertext.to_vec();
        self.aead.open(&nonce, &self.aad, &mut buf)?;
        Ok(buf)
    }

    fn full_segment_len(&self) -> usize {
        self.header.segment_size() as usize + TAG_LEN
    }
}

fn counter(index: u64) -> Result<u32, CryptoError> {
    u32::try_from(index).map_err(|_| CryptoError::TooLarge)
}

/// Streaming encryptor. Write [`Header::encode`] first, then everything it emits.
///
/// Full segments are emitted as soon as they fill; [`Encryptor::finish`] emits the final
/// (possibly empty) segment. At most one segment of plaintext is buffered, in zeroizing memory.
#[derive(Debug)]
pub struct Encryptor {
    cipher: SegmentCipher,
    next_segment: u64,
    buffer: Zeroizing<Vec<u8>>,
}

impl Encryptor {
    /// Starts a new blob.
    pub fn new(dek: &Dek, header: Header) -> Self {
        Self::at(dek, header, 0)
    }

    fn at(dek: &Dek, header: Header, next_segment: u64) -> Self {
        let capacity = header.segment_size() as usize;
        Self {
            cipher: SegmentCipher::new(dek, header),
            next_segment,
            buffer: Zeroizing::new(Vec::with_capacity(capacity)),
        }
    }

    /// The blob header.
    pub const fn header(&self) -> &Header {
        self.cipher.header()
    }

    /// Encrypts `plaintext`, appending every completed segment to `out`.
    pub fn update(&mut self, mut plaintext: &[u8], out: &mut Vec<u8>) -> Result<(), CryptoError> {
        let segment = self.cipher.header().segment_size() as usize;
        while !plaintext.is_empty() {
            let take = (segment - self.buffer.len()).min(plaintext.len());
            self.buffer.extend_from_slice(&plaintext[..take]);
            plaintext = &plaintext[take..];
            if self.buffer.len() == segment {
                self.cipher
                    .seal(self.next_segment, false, &self.buffer, out)?;
                self.buffer.clear();
                self.next_segment += 1;
            }
        }
        Ok(())
    }

    /// Emits the final segment, ending the blob.
    pub fn finish(self, out: &mut Vec<u8>) -> Result<(), CryptoError> {
        self.cipher.seal(self.next_segment, true, &self.buffer, out)
    }

    /// Captures the state needed to continue this blob elsewhere (another request or node).
    ///
    /// It holds no key and no plaintext, so it can be stored as is. Only possible on a segment
    /// boundary; otherwise fails with [`CryptoError::UnalignedCheckpoint`]. tus chunks are
    /// multiples of 5 MiB, so a chunk always ends on a 1 MiB segment boundary.
    pub fn checkpoint(&self) -> Result<EncryptorState, CryptoError> {
        if !self.buffer.is_empty() {
            return Err(CryptoError::UnalignedCheckpoint {
                buffered: self.buffer.len(),
            });
        }
        Ok(EncryptorState {
            header: self.cipher.header().clone(),
            next_segment: self.next_segment,
        })
    }

    /// Continues a blob from `state`. `plaintext_offset` is the number of plaintext bytes the
    /// caller has already committed and must match the checkpoint.
    pub fn resume(
        dek: &Dek,
        state: EncryptorState,
        plaintext_offset: u64,
    ) -> Result<Self, CryptoError> {
        let expected = state.plaintext_offset();
        if plaintext_offset != expected {
            return Err(CryptoError::OffsetMismatch {
                expected,
                actual: plaintext_offset,
            });
        }
        Ok(Self::at(dek, state.header, state.next_segment))
    }
}

const STATE_VERSION: u8 = 1;

/// Serializable encryptor checkpoint: the header (cipher, key version, segment size, nonce
/// prefix) and the next segment index. Contains no secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncryptorState {
    header: Header,
    next_segment: u64,
}

impl EncryptorState {
    /// The blob header.
    pub const fn header(&self) -> &Header {
        &self.header
    }

    /// Index of the next segment to encrypt.
    pub const fn next_segment(&self) -> u64 {
        self.next_segment
    }

    /// Plaintext bytes encrypted so far.
    pub fn plaintext_offset(&self) -> u64 {
        self.next_segment * u64::from(self.header.segment_size())
    }

    /// Ciphertext bytes emitted so far, header included.
    pub fn ciphertext_offset(&self) -> u64 {
        let layout = Layout::of(&self.header);
        layout.header_len() + self.next_segment * (layout.segment_size() + TAG_LEN as u64)
    }

    /// Encodes the state: `version ‖ next segment (u64 BE) ‖ header`.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = vec![STATE_VERSION];
        out.extend_from_slice(&self.next_segment.to_be_bytes());
        out.extend_from_slice(&self.header.encode());
        out
    }

    /// Decodes [`EncryptorState::to_bytes`] output.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, CryptoError> {
        let [STATE_VERSION, rest @ ..] = bytes else {
            return Err(CryptoError::MalformedState);
        };
        let (counter, header) = rest
            .split_first_chunk::<8>()
            .ok_or(CryptoError::MalformedState)?;
        let header = Header::decode(header)?;
        if bytes.len() != 9 + header.encoded_len() {
            return Err(CryptoError::MalformedState);
        }
        Ok(Self {
            header,
            next_segment: u64::from_be_bytes(*counter),
        })
    }
}

/// Streaming decryptor for a whole blob, fed the bytes that follow the header.
///
/// Segments are released as soon as they authenticate. Truncation is only detectable at the
/// end, so callers must treat the output as untrusted until [`Decryptor::finish`] succeeds.
#[derive(Debug)]
pub struct Decryptor {
    cipher: SegmentCipher,
    next_segment: u64,
    buffer: Vec<u8>,
}

impl Decryptor {
    /// Starts decrypting a blob written with `header`.
    pub fn new(dek: &Dek, header: Header) -> Self {
        Self {
            cipher: SegmentCipher::new(dek, header),
            next_segment: 0,
            buffer: Vec::new(),
        }
    }

    /// Decrypts every complete non-final segment in `ciphertext`, appending plaintext to `out`.
    pub fn update(&mut self, mut ciphertext: &[u8], out: &mut Vec<u8>) -> Result<(), CryptoError> {
        let full = self.cipher.full_segment_len();
        while !ciphertext.is_empty() {
            let take = (full - self.buffer.len()).min(ciphertext.len());
            self.buffer.extend_from_slice(&ciphertext[..take]);
            ciphertext = &ciphertext[take..];
            if self.buffer.len() == full {
                out.extend_from_slice(&self.cipher.decrypt_segment(
                    self.next_segment,
                    false,
                    &self.buffer,
                )?);
                self.buffer.clear();
                self.next_segment += 1;
            }
        }
        Ok(())
    }

    /// Decrypts the final segment; fails if it is missing, short or not marked final.
    pub fn finish(self, out: &mut Vec<u8>) -> Result<(), CryptoError> {
        out.extend_from_slice(&self.cipher.decrypt_segment(
            self.next_segment,
            true,
            &self.buffer,
        )?);
        Ok(())
    }
}

/// Encrypts `plaintext` into a complete blob (header included).
pub fn encrypt(dek: &Dek, header: Header, plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let mut out = header.encode();
    let mut encryptor = Encryptor::new(dek, header);
    encryptor.update(plaintext, &mut out)?;
    encryptor.finish(&mut out)?;
    Ok(out)
}

/// Decrypts a complete blob (header included).
pub fn decrypt(dek: &Dek, blob: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let header = Header::decode(blob)?;
    let body = &blob[header.encoded_len()..];
    let mut out = Vec::with_capacity(body.len());
    let mut decryptor = Decryptor::new(dek, header);
    decryptor.update(body, &mut out)?;
    decryptor.finish(&mut out)?;
    Ok(out)
}
