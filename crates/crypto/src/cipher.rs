//! The two supported AEADs behind one small interface.

use aes_gcm::Aes256Gcm;
use chacha20poly1305::XChaCha20Poly1305;
use chacha20poly1305::aead::{AeadInOut, KeyInit, Nonce};

use crate::error::CryptoError;

/// Length of every AEAD tag used by the crate.
pub const TAG_LEN: usize = 16;

/// Length of every symmetric key used by the crate.
pub const KEY_LEN: usize = 32;

/// AEAD used for blob segments and wrapped keys. Its id is stored in every header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CipherKind {
    /// XChaCha20-Poly1305 (192-bit nonces). The default.
    #[default]
    XChaCha20Poly1305,
    /// AES-256-GCM (96-bit nonces), for FIPS-aligned tenants.
    Aes256Gcm,
}

impl CipherKind {
    /// Stable on-disk identifier.
    pub const fn id(self) -> u8 {
        match self {
            Self::XChaCha20Poly1305 => 1,
            Self::Aes256Gcm => 2,
        }
    }

    /// Parses an on-disk identifier.
    pub const fn from_id(id: u8) -> Result<Self, CryptoError> {
        match id {
            1 => Ok(Self::XChaCha20Poly1305),
            2 => Ok(Self::Aes256Gcm),
            other => Err(CryptoError::UnknownCipher(other)),
        }
    }

    /// Nonce length in bytes.
    pub const fn nonce_len(self) -> usize {
        match self {
            Self::XChaCha20Poly1305 => 24,
            Self::Aes256Gcm => 12,
        }
    }
}

/// A keyed AEAD instance.
pub(crate) enum Aead {
    XChaCha(Box<XChaCha20Poly1305>),
    Aes(Box<Aes256Gcm>),
}

impl Aead {
    pub(crate) fn new(kind: CipherKind, key: &[u8; KEY_LEN]) -> Self {
        match kind {
            CipherKind::XChaCha20Poly1305 => {
                Self::XChaCha(Box::new(XChaCha20Poly1305::new(key.into())))
            }
            CipherKind::Aes256Gcm => Self::Aes(Box::new(Aes256Gcm::new(key.into()))),
        }
    }

    /// Encrypts `buf` in place and appends the tag. `nonce` must have the cipher's nonce length.
    pub(crate) fn seal(&self, nonce: &[u8], aad: &[u8], buf: &mut Vec<u8>) {
        let sealed = match self {
            Self::XChaCha(c) => c.encrypt_in_place(&nonce_of::<XChaCha20Poly1305>(nonce), aad, buf),
            Self::Aes(c) => c.encrypt_in_place(&nonce_of::<Aes256Gcm>(nonce), aad, buf),
        };
        // Both ciphers only fail on inputs far beyond a 32-bit-length segment.
        sealed.expect("AEAD encryption of a bounded segment cannot fail");
    }

    /// Verifies and decrypts `buf` in place, removing the tag.
    pub(crate) fn open(
        &self,
        nonce: &[u8],
        aad: &[u8],
        buf: &mut Vec<u8>,
    ) -> Result<(), CryptoError> {
        let opened = match self {
            Self::XChaCha(c) => c.decrypt_in_place(&nonce_of::<XChaCha20Poly1305>(nonce), aad, buf),
            Self::Aes(c) => c.decrypt_in_place(&nonce_of::<Aes256Gcm>(nonce), aad, buf),
        };
        opened.map_err(|_| CryptoError::Integrity)
    }
}

fn nonce_of<A: AeadInOut>(bytes: &[u8]) -> Nonce<A> {
    Nonce::<A>::try_from(bytes).expect("nonce length is fixed by the cipher kind")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        hex::decode(s).unwrap()
    }

    fn key(s: &str) -> [u8; KEY_LEN] {
        unhex(s).try_into().unwrap()
    }

    /// draft-irtf-cfrg-xchacha-03, appendix A.3.1.
    #[test]
    fn xchacha_known_answer() {
        let cipher = Aead::new(
            CipherKind::XChaCha20Poly1305,
            &key("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f"),
        );
        let nonce = unhex("404142434445464748494a4b4c4d4e4f5051525354555657");
        let aad = unhex("50515253c0c1c2c3c4c5c6c7");
        let plaintext = b"Ladies and Gentlemen of the class of '99: If I could offer you only one \
tip for the future, sunscreen would be it.";
        let expected = unhex(concat!(
            "bd6d179d3e83d43b9576579493c0e939572a1700252bfaccbed2902c21396cbb",
            "731c7f1b0b4aa6440bf3a82f4eda7e39ae64c6708c54c216cb96b72e1213b452",
            "2f8c9ba40db5d945b11b69b982c1bb9e3f3fac2bc369488f76b2383565d3fff9",
            "21f9664c97637da9768812f615c68b13b52e",
            "c0875924c1c7987947deafd8780acf49",
        ));
        let mut buf = plaintext.to_vec();
        cipher.seal(&nonce, &aad, &mut buf);
        assert_eq!(buf, expected);
        cipher.open(&nonce, &aad, &mut buf).unwrap();
        assert_eq!(buf, plaintext);
    }

    /// NIST CAVP `gcmEncryptExtIV256.rsp`, 256-bit key, 96-bit IV, 128-bit plaintext and AAD.
    #[test]
    fn aes_gcm_known_answer() {
        let cipher = Aead::new(
            CipherKind::Aes256Gcm,
            &key("92e11dcdaa866f5ce790fd24501f92509aacf4cb8b1339d50c9c1240935dd08b"),
        );
        let nonce = unhex("ac93a1a6145299bde902f21a");
        let aad = unhex("1e0889016f67601c8ebea4943bc23ad6");
        let mut buf = unhex("2d71bcfa914e4ac045b2aa60955fad24");
        cipher.seal(&nonce, &aad, &mut buf);
        assert_eq!(
            buf,
            unhex("8995ae2e6df3dbf96fac7b7137bae67feca5aa77d51d4a0a14d9c51e1da474ab")
        );
    }

    #[test]
    fn open_rejects_a_flipped_bit() {
        let cipher = Aead::new(CipherKind::Aes256Gcm, &[7; KEY_LEN]);
        let nonce = [0; 12];
        let mut buf = b"payload".to_vec();
        cipher.seal(&nonce, b"", &mut buf);
        buf[0] ^= 1;
        assert_eq!(
            cipher.open(&nonce, b"", &mut buf),
            Err(CryptoError::Integrity)
        );
    }

    #[test]
    fn cipher_ids_round_trip() {
        for kind in [CipherKind::XChaCha20Poly1305, CipherKind::Aes256Gcm] {
            assert_eq!(CipherKind::from_id(kind.id()), Ok(kind));
        }
        assert_eq!(CipherKind::from_id(9), Err(CryptoError::UnknownCipher(9)));
    }
}
