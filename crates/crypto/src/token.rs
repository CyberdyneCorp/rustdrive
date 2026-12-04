//! Bearer tokens of share links and file requests (decision B8).
//!
//! A token is 32 random bytes, sent as base64url without padding (43 characters). Only its
//! SHA-256 is stored, so a database leak opens nothing.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::error::CryptoError;
use crate::keys::fill_random;

/// Bytes of randomness in a token.
pub const TOKEN_LEN: usize = 32;

/// A freshly generated or presented token. Never printed.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct Token([u8; TOKEN_LEN]);

impl Token {
    /// A new random token.
    pub fn generate() -> Result<Self, CryptoError> {
        let mut bytes = [0u8; TOKEN_LEN];
        fill_random(&mut bytes)?;
        Ok(Self(bytes))
    }

    /// A token presented by a client, already decoded.
    pub const fn from_bytes(bytes: [u8; TOKEN_LEN]) -> Self {
        Self(bytes)
    }

    /// Parses the URL form; `None` unless it is exactly 32 bytes of unpadded base64url.
    pub fn decode(encoded: &str) -> Option<Self> {
        let bytes: [u8; TOKEN_LEN] = URL_SAFE_NO_PAD.decode(encoded).ok()?.try_into().ok()?;
        Some(Self(bytes))
    }

    /// The URL form: base64url without padding.
    pub fn encode(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.0)
    }

    /// The stored form: SHA-256 of the raw bytes.
    pub fn hash(&self) -> [u8; 32] {
        Sha256::digest(self.0).into()
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(..)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_random_43_character_base64url_strings() {
        let a = Token::generate().unwrap();
        let b = Token::generate().unwrap();
        assert_ne!(a.encode(), b.encode());
        assert_eq!(Token::decode(&a.encode()).unwrap().hash(), a.hash());
        assert!(Token::decode(&a.encode()[..42]).is_none());
        assert!(Token::decode("not a token").is_none());
        assert_eq!(a.encode().len(), 43);
        assert!(
            a.encode()
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        );
    }

    #[test]
    fn the_hash_is_sha256_of_the_raw_bytes() {
        let t = Token::from_bytes([0; TOKEN_LEN]);
        assert_eq!(
            hex::encode(t.hash()),
            "66687aadf862bd776c8fc18b8e9f8e20089714856ee233b3902a591d0d5f2925"
        );
        assert_eq!(format!("{t:?}"), "Token(..)");
    }
}
