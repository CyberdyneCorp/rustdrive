//! Key material, key derivation, keyed names and DEK wrapping.
//!
//! Every secret type zeroizes its bytes on drop, redacts itself in `Debug`, and has no
//! `PartialEq` (comparisons would not be constant time).

use hkdf::Hkdf;
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::cipher::{Aead, CipherKind, KEY_LEN, TAG_LEN};
use crate::error::CryptoError;

/// Fills `buf` from the operating system's random number generator.
pub(crate) fn fill_random(buf: &mut [u8]) -> Result<(), CryptoError> {
    getrandom::fill(buf).map_err(|_| CryptoError::Random)
}

macro_rules! secret_key {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Zeroize, ZeroizeOnDrop)]
        #[repr(transparent)]
        pub struct $name([u8; KEY_LEN]);

        impl $name {
            /// Wraps existing key bytes (for example, unwrapped by the KMS).
            pub const fn from_bytes(bytes: [u8; KEY_LEN]) -> Self {
                Self(bytes)
            }

            /// Generates a fresh random key.
            pub fn generate() -> Result<Self, CryptoError> {
                let mut bytes = Zeroizing::new([0u8; KEY_LEN]);
                fill_random(bytes.as_mut())?;
                Ok(Self(*bytes))
            }

            /// The raw key bytes. Only hand them to a KMS or to storage after wrapping.
            pub const fn expose_secret(&self) -> &[u8; KEY_LEN] {
                &self.0
            }
        }

        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(concat!(stringify!($name), "(<redacted>)"))
            }
        }
    };
}

secret_key!(
    /// Per-blob data-encryption key. Stored only wrapped under the tenant KEK.
    Dek
);
secret_key!(
    /// Tenant key-encryption key. Stored only wrapped by the KMS master key.
    Kek
);
secret_key!(
    /// Tenant secret for convergent DEKs and content locators.
    ConvergenceSecret
);
secret_key!(
    /// Tenant secret for blob-storage object names. Distinct from [`ConvergenceSecret`].
    ObjectKeySecret
);

const DEK_SALT: &[u8] = b"rustdrive/v1/convergent-dek";
const LOCATOR_LABEL: &[u8] = b"rustdrive/v1/locator";
const OBJECT_NAME_LABEL: &[u8] = b"rustdrive/v1/object-name";
const WRAP_LABEL: &[u8] = b"rustdrive/v1/dek-wrap";
const WRAP_VERSION: u8 = 1;
const DEK_CHECK_LABEL: &[u8] = b"rustdrive/v1/dek-check";
/// Length of the key check value stored in an encryptor state.
pub(crate) const KEY_CHECK_LEN: usize = 16;

/// SHA-256 of a blob's plaintext.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ContentHash([u8; 32]);

impl ContentHash {
    /// Hashes `data` in one call. Use [`crate::ResumableSha256`] for streams.
    pub fn of(data: &[u8]) -> Self {
        Self(Sha256::digest(data).into())
    }

    /// Wraps a digest computed elsewhere.
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The digest bytes.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// Per-tenant content identifier used for dedup: `HMAC-SHA256(convergence secret, label ‖ hash)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Locator([u8; 32]);

impl Locator {
    /// Wraps a locator read from storage.
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The locator bytes.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// Opaque blob-storage object name (lowercase hex of 32 bytes).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ObjectName(String);

impl ObjectName {
    /// A random name, for confidential blobs and staging objects.
    pub fn random() -> Result<Self, CryptoError> {
        let mut bytes = [0u8; 32];
        fill_random(&mut bytes)?;
        Ok(Self(hex::encode(bytes)))
    }

    /// The name as a string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ObjectName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

pub(crate) fn hkdf_sha256(salt: &[u8], ikm: &[u8], info: &[u8], okm: &mut [u8]) {
    Hkdf::<Sha256>::new(Some(salt), ikm)
        .expand(info, okm)
        .expect("output length is far below the HKDF-SHA256 limit");
}

pub(crate) fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut mac =
        <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("HMAC accepts keys of any length");
    for part in parts {
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

impl Dek {
    /// Convergent DEK: `HKDF-SHA256(salt = label, ikm = convergence secret, info = hash)`.
    ///
    /// Identical content yields the same DEK within a tenant and different DEKs across tenants.
    pub fn convergent(secret: &ConvergenceSecret, content: &ContentHash) -> Self {
        let mut okm = [0u8; KEY_LEN];
        hkdf_sha256(DEK_SALT, &secret.0, &content.0, &mut okm);
        let dek = Self(okm);
        okm.zeroize();
        dek
    }

    /// Key check value binding a resumable encryptor state to this DEK:
    /// the first 16 bytes of `HMAC-SHA256(dek, "rustdrive/v1/dek-check" ‖ nonce prefix)`.
    pub(crate) fn check_value(&self, nonce_prefix: &[u8]) -> [u8; KEY_CHECK_LEN] {
        let mac = self.check_mac(nonce_prefix).finalize().into_bytes();
        let mut out = [0u8; KEY_CHECK_LEN];
        out.copy_from_slice(&mac[..KEY_CHECK_LEN]);
        out
    }

    /// Compares `check` with [`Dek::check_value`] in constant time.
    pub(crate) fn verify_check_value(
        &self,
        nonce_prefix: &[u8],
        check: &[u8; KEY_CHECK_LEN],
    ) -> Result<(), CryptoError> {
        self.check_mac(nonce_prefix)
            .verify_truncated_left(check)
            .map_err(|_| CryptoError::KeyMismatch)
    }

    fn check_mac(&self, nonce_prefix: &[u8]) -> Hmac<Sha256> {
        let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(&self.0)
            .expect("HMAC accepts keys of any length");
        mac.update(DEK_CHECK_LABEL);
        mac.update(nonce_prefix);
        mac
    }
}

impl ConvergenceSecret {
    /// The tenant's dedup locator for `content`.
    pub fn locator(&self, content: &ContentHash) -> Locator {
        Locator(hmac_sha256(&self.0, &[LOCATOR_LABEL, &content.0]))
    }
}

impl ObjectKeySecret {
    /// The tenant's blob-storage object name for `content`.
    pub fn object_name(&self, content: &ContentHash) -> ObjectName {
        ObjectName(hex::encode(hmac_sha256(
            &self.0,
            &[OBJECT_NAME_LABEL, &content.0],
        )))
    }
}

/// A DEK sealed under a KEK: `version ‖ cipher ‖ nonce ‖ AEAD(dek) ‖ tag`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrappedDek(Vec<u8>);

impl WrappedDek {
    /// Parses stored bytes, checking only their shape.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, CryptoError> {
        let [version, cipher, ..] = bytes[..] else {
            return Err(CryptoError::MalformedWrappedKey);
        };
        if version != WRAP_VERSION {
            return Err(CryptoError::MalformedWrappedKey);
        }
        let kind = CipherKind::from_id(cipher)?;
        if bytes.len() != wrapped_len(kind) {
            return Err(CryptoError::MalformedWrappedKey);
        }
        Ok(Self(bytes))
    }

    /// The bytes to store.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The AEAD the DEK was wrapped with.
    pub fn cipher(&self) -> CipherKind {
        CipherKind::from_id(self.0[1]).expect("validated on construction")
    }
}

const fn wrapped_len(kind: CipherKind) -> usize {
    2 + kind.nonce_len() + KEY_LEN + TAG_LEN
}

fn wrap_aad(cipher: CipherKind, context: &[u8]) -> Vec<u8> {
    [WRAP_LABEL, &[WRAP_VERSION, cipher.id()], context].concat()
}

impl Kek {
    /// Wraps `dek` with a fresh random nonce.
    ///
    /// `context` is bound as associated data (for example the tenant id and KEK version) and
    /// must be passed again to [`Kek::unwrap`].
    pub fn wrap(
        &self,
        dek: &Dek,
        cipher: CipherKind,
        context: &[u8],
    ) -> Result<WrappedDek, CryptoError> {
        let mut nonce = vec![0u8; cipher.nonce_len()];
        fill_random(&mut nonce)?;
        Ok(self.wrap_with_nonce(dek, cipher, &nonce, context))
    }

    pub(crate) fn wrap_with_nonce(
        &self,
        dek: &Dek,
        cipher: CipherKind,
        nonce: &[u8],
        context: &[u8],
    ) -> WrappedDek {
        let mut sealed = dek.0.to_vec();
        Aead::new(cipher, &self.0).seal(nonce, &wrap_aad(cipher, context), &mut sealed);
        WrappedDek([&[WRAP_VERSION, cipher.id()], nonce, &sealed].concat())
    }

    /// Recovers the DEK, failing with [`CryptoError::Integrity`] for a wrong KEK or context.
    pub fn unwrap(&self, wrapped: &WrappedDek, context: &[u8]) -> Result<Dek, CryptoError> {
        let cipher = wrapped.cipher();
        let (nonce, sealed) = wrapped.0[2..].split_at(cipher.nonce_len());
        let mut buf = Zeroizing::new(sealed.to_vec());
        Aead::new(cipher, &self.0).open(nonce, &wrap_aad(cipher, context), &mut buf)?;
        let mut bytes: [u8; KEY_LEN] = buf[..].try_into().map_err(|_| CryptoError::Integrity)?;
        let dek = Dek(bytes);
        bytes.zeroize();
        Ok(dek)
    }

    /// Seals small state (a resumable upload's hash and encryptor checkpoint) with a fresh
    /// random nonce: `version ‖ cipher id ‖ nonce ‖ AEAD(KEK, plaintext) ‖ tag`, with
    /// `"rustdrive/v1/kek-seal" ‖ version ‖ cipher id ‖ context` as associated data. The label
    /// differs from DEK wrapping, so sealed state never opens as a wrapped DEK or the reverse.
    pub fn seal(
        &self,
        cipher: CipherKind,
        plaintext: &[u8],
        context: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        let mut nonce = vec![0u8; cipher.nonce_len()];
        fill_random(&mut nonce)?;
        let mut sealed = plaintext.to_vec();
        Aead::new(cipher, &self.0).seal(&nonce, &seal_aad(cipher, context), &mut sealed);
        Ok([&[SEAL_VERSION, cipher.id()], nonce.as_slice(), &sealed].concat())
    }

    /// Opens what [`Kek::seal`] produced, failing with [`CryptoError::Integrity`] for a wrong
    /// KEK or context or any modification.
    pub fn open(&self, sealed: &[u8], context: &[u8]) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        let [SEAL_VERSION, cipher, rest @ ..] = sealed else {
            return Err(CryptoError::MalformedState);
        };
        let cipher = CipherKind::from_id(*cipher)?;
        if rest.len() < cipher.nonce_len() + TAG_LEN {
            return Err(CryptoError::MalformedState);
        }
        let (nonce, body) = rest.split_at(cipher.nonce_len());
        let mut buf = Zeroizing::new(body.to_vec());
        Aead::new(cipher, &self.0).open(nonce, &seal_aad(cipher, context), &mut buf)?;
        Ok(buf)
    }
}

const SEAL_LABEL: &[u8] = b"rustdrive/v1/kek-seal";
const SEAL_VERSION: u8 = 1;

fn seal_aad(cipher: CipherKind, context: &[u8]) -> Vec<u8> {
    [SEAL_LABEL, &[SEAL_VERSION, cipher.id()], context].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        hex::decode(s).unwrap()
    }

    /// RFC 5869 appendix A.1–A.3 (HKDF-SHA256).
    #[test]
    fn hkdf_rfc5869_vectors() {
        let cases: [(&str, &str, &str, &str); 3] = [
            (
                "0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b",
                "000102030405060708090a0b0c",
                "f0f1f2f3f4f5f6f7f8f9",
                "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf\
                 34007208d5b887185865",
            ),
            (
                "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\
                 202122232425262728292a2b2c2d2e2f303132333435363738393a3b3c3d3e3f\
                 404142434445464748494a4b4c4d4e4f",
                "606162636465666768696a6b6c6d6e6f707172737475767778797a7b7c7d7e7f\
                 808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f\
                 a0a1a2a3a4a5a6a7a8a9aaabacadaeaf",
                "b0b1b2b3b4b5b6b7b8b9babbbcbdbebfc0c1c2c3c4c5c6c7c8c9cacbcccdcecf\
                 d0d1d2d3d4d5d6d7d8d9dadbdcdddedfe0e1e2e3e4e5e6e7e8e9eaebecedeeef\
                 f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff",
                "b11e398dc80327a1c8e7f78c596a49344f012eda2d4efad8a050cc4c19afa97c\
                 59045a99cac7827271cb41c65e590e09da3275600c2f09b8367793a9aca3db71\
                 cc30c58179ec3e87c14c01d5c1f3434f1d87",
            ),
            (
                "0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b",
                "",
                "",
                "8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d\
                 9d201395faa4b61a96c8",
            ),
        ];
        for (ikm, salt, info, okm) in cases {
            let okm = unhex(&okm.replace(' ', ""));
            let mut out = vec![0u8; okm.len()];
            hkdf_sha256(
                &unhex(salt),
                &unhex(&ikm.replace(' ', "")),
                &unhex(&info.replace(' ', "")),
                &mut out,
            );
            assert_eq!(out, okm);
        }
    }

    /// RFC 4231 test cases 1 and 2 (HMAC-SHA256).
    #[test]
    fn hmac_rfc4231_vectors() {
        assert_eq!(
            hex::encode(hmac_sha256(&[0x0b; 20], &[b"Hi There"])),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        assert_eq!(
            hex::encode(hmac_sha256(
                b"Jefe",
                &[b"what do ya want ", b"for nothing?"]
            )),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    /// Pins the derivation labels: changing them silently would break dedup and decryption.
    #[test]
    fn derivations_match_their_definitions() {
        let secret = [0x11; 32];
        let content = ContentHash::of(b"hello");
        let mut expected_dek = [0u8; 32];
        hkdf_sha256(
            b"rustdrive/v1/convergent-dek",
            &secret,
            content.as_bytes(),
            &mut expected_dek,
        );
        let dek = Dek::convergent(&ConvergenceSecret::from_bytes(secret), &content);
        assert_eq!(dek.expose_secret(), &expected_dek);

        let mut locator_input = b"rustdrive/v1/locator".to_vec();
        locator_input.extend_from_slice(content.as_bytes());
        let locator = ConvergenceSecret::from_bytes(secret).locator(&content);
        assert_eq!(locator.as_bytes(), &hmac_sha256(&secret, &[&locator_input]));

        let mut name_input = b"rustdrive/v1/object-name".to_vec();
        name_input.extend_from_slice(content.as_bytes());
        let name = ObjectKeySecret::from_bytes(secret).object_name(&content);
        assert_eq!(
            name.as_str(),
            hex::encode(hmac_sha256(&secret, &[&name_input]))
        );
    }

    #[test]
    fn content_hash_is_sha256() {
        assert_eq!(
            hex::encode(ContentHash::of(b"abc").as_bytes()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn convergent_dek_is_per_content_and_per_tenant() {
        let a = ConvergenceSecret::from_bytes([1; 32]);
        let b = ConvergenceSecret::from_bytes([2; 32]);
        let x = ContentHash::of(b"x");
        let y = ContentHash::of(b"y");
        let same = Dek::convergent(&a, &x);
        assert_eq!(
            same.expose_secret(),
            Dek::convergent(&a, &x).expose_secret()
        );
        assert_ne!(
            same.expose_secret(),
            Dek::convergent(&a, &y).expose_secret()
        );
        assert_ne!(
            same.expose_secret(),
            Dek::convergent(&b, &x).expose_secret()
        );
        assert_ne!(a.locator(&x), b.locator(&x));
    }

    #[test]
    fn locator_and_object_name_differ_even_under_the_same_secret() {
        let content = ContentHash::of(b"file");
        let locator = ConvergenceSecret::from_bytes([3; 32]).locator(&content);
        let name = ObjectKeySecret::from_bytes([3; 32]).object_name(&content);
        assert_ne!(hex::encode(locator.as_bytes()), name.as_str());
        assert_ne!(name.as_str(), hex::encode(content.as_bytes()));
    }

    #[test]
    fn random_keys_and_names_differ() {
        assert_ne!(
            Dek::generate().unwrap().expose_secret(),
            Dek::generate().unwrap().expose_secret()
        );
        let name = ObjectName::random().unwrap();
        assert_eq!(name.as_str().len(), 64);
        assert_ne!(name, ObjectName::random().unwrap());
    }

    /// Regression vector for the wrapped-key layout (the AEADs themselves have published
    /// vectors in `cipher.rs`).
    #[test]
    fn wrap_known_answer() {
        let kek = Kek::from_bytes([0x42; 32]);
        let dek = Dek::from_bytes([0x24; 32]);
        let nonce = [0x01; 24];
        let wrapped = kek.wrap_with_nonce(&dek, CipherKind::XChaCha20Poly1305, &nonce, b"tenant-a");
        let mut sealed = [0x24; 32].to_vec();
        let aad = [b"rustdrive/v1/dek-wrap".as_slice(), &[1, 1], b"tenant-a"].concat();
        Aead::new(CipherKind::XChaCha20Poly1305, &[0x42; 32]).seal(&nonce, &aad, &mut sealed);
        assert_eq!(
            wrapped.as_bytes(),
            [&[1u8, 1][..], &nonce, &sealed].concat()
        );
        assert_eq!(
            hex::encode(wrapped.as_bytes()),
            WRAP_VECTOR,
            "wrapped-key encoding changed"
        );
    }

    const WRAP_VECTOR: &str = concat!(
        "0101",
        "010101010101010101010101010101010101010101010101",
        "43cc009244241eb4060bd43b45fa6306f2aa82c6030f4fcf401e196337044ca2",
        "e3f00517918ddf5171c116d998cd752f",
    );

    #[test]
    fn wrap_round_trips_with_both_ciphers() {
        let kek = Kek::generate().unwrap();
        let dek = Dek::generate().unwrap();
        for cipher in [CipherKind::XChaCha20Poly1305, CipherKind::Aes256Gcm] {
            let wrapped = kek.wrap(&dek, cipher, b"ctx").unwrap();
            assert_eq!(wrapped.cipher(), cipher);
            let parsed = WrappedDek::from_bytes(wrapped.as_bytes().to_vec()).unwrap();
            assert_eq!(
                kek.unwrap(&parsed, b"ctx").unwrap().expose_secret(),
                dek.expose_secret()
            );
        }
    }

    #[test]
    fn unwrap_rejects_wrong_kek_context_or_tampering() {
        let kek = Kek::generate().unwrap();
        let wrapped = kek
            .wrap(&Dek::generate().unwrap(), CipherKind::Aes256Gcm, b"ctx")
            .unwrap();
        let other = Kek::generate().unwrap();
        assert_eq!(
            other.unwrap(&wrapped, b"ctx").unwrap_err(),
            CryptoError::Integrity
        );
        assert_eq!(
            kek.unwrap(&wrapped, b"other").unwrap_err(),
            CryptoError::Integrity
        );
        let mut bytes = wrapped.as_bytes().to_vec();
        *bytes.last_mut().unwrap() ^= 1;
        let tampered = WrappedDek::from_bytes(bytes).unwrap();
        assert_eq!(
            kek.unwrap(&tampered, b"ctx").unwrap_err(),
            CryptoError::Integrity
        );
    }

    #[test]
    fn sealed_state_round_trips_and_rejects_wrong_kek_context_or_tampering() {
        let kek = Kek::generate().unwrap();
        for cipher in [CipherKind::XChaCha20Poly1305, CipherKind::Aes256Gcm] {
            let sealed = kek.seal(cipher, b"hash state", b"ctx").unwrap();
            assert_eq!(&kek.open(&sealed, b"ctx").unwrap()[..], b"hash state");
            assert_ne!(sealed, kek.seal(cipher, b"hash state", b"ctx").unwrap());
            assert!(!sealed.windows(10).any(|w| w == b"hash state"));
            assert_eq!(
                kek.open(&sealed, b"other").unwrap_err(),
                CryptoError::Integrity
            );
            let other = Kek::generate().unwrap();
            assert_eq!(
                other.open(&sealed, b"ctx").unwrap_err(),
                CryptoError::Integrity
            );
            let mut tampered = sealed.clone();
            *tampered.last_mut().unwrap() ^= 1;
            assert_eq!(
                kek.open(&tampered, b"ctx").unwrap_err(),
                CryptoError::Integrity
            );
        }
        for bad in [&[][..], &[1], &[1, 1, 0], &[2, 1, 0, 0]] {
            assert!(kek.open(bad, b"ctx").is_err());
        }
    }

    /// Sealing and wrapping use distinct labels: a wrapped DEK never opens as sealed state.
    #[test]
    fn sealed_state_and_wrapped_deks_do_not_mix() {
        let kek = Kek::generate().unwrap();
        let cipher = CipherKind::XChaCha20Poly1305;
        let wrapped = kek.wrap(&Dek::generate().unwrap(), cipher, b"ctx").unwrap();
        assert_eq!(
            kek.open(wrapped.as_bytes(), b"ctx").unwrap_err(),
            CryptoError::Integrity
        );
        let sealed = kek.seal(cipher, &[7; KEY_LEN], b"ctx").unwrap();
        let as_wrapped = WrappedDek::from_bytes(sealed).unwrap();
        assert_eq!(
            kek.unwrap(&as_wrapped, b"ctx").unwrap_err(),
            CryptoError::Integrity
        );
    }

    #[test]
    fn wrapped_dek_rejects_bad_shapes() {
        for bad in [vec![], vec![1], vec![2, 1], vec![1, 9], vec![1, 1, 0, 0]] {
            assert!(WrappedDek::from_bytes(bad).is_err());
        }
    }

    #[test]
    fn secret_types_zeroize_on_drop() {
        fn assert_zeroize_on_drop<T: ZeroizeOnDrop>() {}
        assert_zeroize_on_drop::<Dek>();
        assert_zeroize_on_drop::<Kek>();
        assert_zeroize_on_drop::<ConvergenceSecret>();
        assert_zeroize_on_drop::<ObjectKeySecret>();
    }

    /// Runs `Dek`'s destructor in place and inspects the memory it leaves behind.
    #[test]
    #[allow(unsafe_code)]
    fn dek_memory_is_zero_after_drop() {
        let mut slot = std::mem::MaybeUninit::new(Dek::from_bytes([0xAA; 32]));
        // SAFETY: `slot` holds an initialized `Dek`, which is `repr(transparent)` over
        // `[u8; 32]`. After `drop_in_place` the storage is still owned by `slot` and holds
        // initialized bytes; it is only read as a byte array and never used as a `Dek` again.
        let left_behind = unsafe {
            std::ptr::drop_in_place(slot.as_mut_ptr());
            std::ptr::read(slot.as_ptr().cast::<[u8; 32]>())
        };
        assert_eq!(left_behind, [0; 32]);
    }

    #[test]
    fn explicit_zeroize_clears_key_bytes() {
        let mut kek = Kek::from_bytes([0x55; 32]);
        kek.zeroize();
        assert_eq!(kek.expose_secret(), &[0; 32]);
    }

    #[test]
    fn debug_redacts_secrets() {
        let dek = Dek::from_bytes([0xAB; 32]);
        assert_eq!(format!("{dek:?}"), "Dek(<redacted>)");
    }
}
