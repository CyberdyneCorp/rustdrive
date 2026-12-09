//! The installation wallet (decision C11): an Arweave JWK (RSA, 4096-bit modulus, public
//! exponent 65537) read from `arweave.wallet_file` by the `worker` role only.
//!
//! Signatures are RSA-PSS over SHA-256 with a 32-byte salt, as arweave-js signs in browsers;
//! verifiers detect the salt length, which also accepts Node's maximal salts (the vectors
//! made by arbundles use those). The address is the base64url SHA-256 of the modulus. The key
//! is never logged: `Debug` shows the address only, and the decoded JWK fields are zeroized.

use std::fmt;
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rsa::signature::Verifier;
use rsa::traits::PublicKeyParts;
use rsa::{BoxedUint, PrivateKey, PublicKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

/// Bytes of the modulus (the data-item `owner`) and of a signature: signature type 1 needs
/// exactly 4096 bits.
pub const OWNER_LEN: usize = 512;
const MODULUS_BITS: u32 = 4096;

/// Why a wallet could not be used. Never carries key material.
#[derive(Debug, thiserror::Error)]
pub enum WalletError {
    #[error("the wallet file cannot be read")]
    Unreadable(#[source] std::io::Error),
    #[error("the wallet is not an Arweave JWK: {0}")]
    Invalid(&'static str),
    #[error("the signature could not be made")]
    Signing,
}

/// The JWK members a signing key needs; zeroized when dropped.
#[derive(Deserialize, Zeroize, ZeroizeOnDrop)]
struct Jwk {
    kty: String,
    n: String,
    e: String,
    d: String,
    p: String,
    q: String,
}

/// The installation's signing key.
pub struct Wallet {
    key: PrivateKey,
    owner: Vec<u8>,
    address: String,
}

impl Wallet {
    /// Reads `path`.
    pub fn load(path: &Path) -> Result<Self, WalletError> {
        let json = Zeroizing::new(std::fs::read(path).map_err(WalletError::Unreadable)?);
        Self::from_jwk(&json)
    }

    /// Parses an Arweave JWK.
    pub fn from_jwk(json: &[u8]) -> Result<Self, WalletError> {
        let jwk: Jwk =
            serde_json::from_slice(json).map_err(|_| WalletError::Invalid("not a JWK"))?;
        if jwk.kty != "RSA" {
            return Err(WalletError::Invalid("kty is not RSA"));
        }
        let owner = decode(&jwk.n)?.to_vec();
        if owner.len() != OWNER_LEN || owner[0] & 0x80 == 0 {
            return Err(WalletError::Invalid("the modulus is not 4096 bits"));
        }
        let half = MODULUS_BITS / 2;
        let key = PrivateKey::from_components(
            secret(&owner, MODULUS_BITS)?,
            BoxedUint::from_be_slice_vartime(&decode(&jwk.e)?),
            secret(&decode(&jwk.d)?, MODULUS_BITS)?,
            vec![
                secret(&decode(&jwk.p)?, half)?,
                secret(&decode(&jwk.q)?, half)?,
            ],
        )
        .map_err(|_| WalletError::Invalid("the key components do not form an RSA key"))?;
        let address = address_of(&owner);
        Ok(Self {
            key,
            owner,
            address,
        })
    }

    /// The modulus, big-endian, [`OWNER_LEN`] bytes: a data item's `owner`.
    pub fn owner(&self) -> &[u8] {
        &self.owner
    }

    /// The wallet address (`arweave.wallet_address`).
    pub fn address(&self) -> &str {
        &self.address
    }

    /// RSA-PSS (SHA-256, 32-byte salt) over `message`; [`OWNER_LEN`] bytes.
    pub fn sign(&self, message: &[u8]) -> Result<Vec<u8>, WalletError> {
        let signature = self
            .key
            .pss_sign::<Sha256>(message)
            .map_err(|_| WalletError::Signing)?;
        if signature.len() != OWNER_LEN {
            return Err(WalletError::Signing);
        }
        Ok(signature)
    }
}

impl fmt::Debug for Wallet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Wallet")
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}

/// The address of the wallet whose modulus is `owner`.
pub fn address_of(owner: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(owner))
}

/// Whether `signature` is an RSA-PSS (SHA-256, any salt length) signature of `message` by the
/// wallet whose modulus is `owner` (exponent 65537).
pub fn verify(owner: &[u8], message: &[u8], signature: &[u8]) -> bool {
    let Ok(key) = PublicKey::new(
        BoxedUint::from_be_slice_vartime(owner),
        BoxedUint::from(65_537u32),
    ) else {
        return false;
    };
    if key.size() != signature.len() {
        return false;
    }
    let Ok(signature) = rsa::pss::Signature::try_from(signature) else {
        return false;
    };
    rsa::pss::VerifyingKey::<Sha256>::new_with_auto_salt_len(key)
        .verify(message, &signature)
        .is_ok()
}

fn decode(value: &str) -> Result<Zeroizing<Vec<u8>>, WalletError> {
    URL_SAFE_NO_PAD
        .decode(value)
        .map(Zeroizing::new)
        .map_err(|_| WalletError::Invalid("a member is not base64url"))
}

fn secret(bytes: &[u8], bits: u32) -> Result<BoxedUint, WalletError> {
    BoxedUint::from_be_slice(bytes, bits).map_err(|_| WalletError::Invalid("a member is too large"))
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) const TEST_WALLET: &[u8] = include_bytes!("../testdata/test-wallet.json");

    #[test]
    fn the_test_wallet_signs_and_verifies() {
        let wallet = Wallet::from_jwk(TEST_WALLET).unwrap();
        assert_eq!(wallet.owner().len(), OWNER_LEN);
        assert_eq!(wallet.address().len(), 43);
        let signature = wallet.sign(b"message").unwrap();
        assert!(verify(wallet.owner(), b"message", &signature));
        assert!(!verify(wallet.owner(), b"other", &signature));
        assert!(!verify(wallet.owner(), b"message", &signature[1..]));
    }

    #[test]
    fn debug_shows_only_the_address() {
        let wallet = Wallet::from_jwk(TEST_WALLET).unwrap();
        let shown = format!("{wallet:?}");
        assert!(shown.contains(wallet.address()));
        assert!(!shown.contains("key"), "{shown}");
    }

    #[test]
    fn other_documents_are_refused() {
        for json in [
            &b"{}"[..],
            br#"{"kty":"EC","n":"AQAB","e":"AQAB","d":"AQ","p":"AQ","q":"AQ"}"#,
            br#"{"kty":"RSA","n":"AQAB","e":"AQAB","d":"AQ","p":"AQ","q":"AQ"}"#,
            b"not json",
        ] {
            assert!(Wallet::from_jwk(json).is_err());
        }
        let missing = Wallet::load(Path::new("/nonexistent/wallet.json"));
        assert!(matches!(missing, Err(WalletError::Unreadable(_))));
    }

    #[test]
    fn a_modulus_with_mismatched_primes_is_refused() {
        let mut jwk: serde_json::Value = serde_json::from_slice(TEST_WALLET).unwrap();
        jwk["p"] = jwk["q"].clone();
        let tampered = serde_json::to_vec(&jwk).unwrap();
        assert!(Wallet::from_jwk(&tampered).is_err());
    }
}
