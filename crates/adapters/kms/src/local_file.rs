//! `local-file`: a master secret in a local file, for development and tests only.
//!
//! The file holds 32 random bytes as 64 hex characters (`openssl rand -hex 32`); trailing
//! whitespace is ignored. It must be a regular file that only its owner can read or write
//! (mode `0600` or stricter); anything wider is refused.
//!
//! For each key id the adapter derives, with HKDF-SHA256 over the master secret:
//! - a wrapping key: XChaCha20-Poly1305, random 192-bit nonce, the key id as associated data.
//!   Wrapped bytes are `version (1) ‖ nonce (24) ‖ ciphertext ‖ tag (16)`.
//! - an Ed25519 signing key.

use std::fmt;
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::path::Path;

use async_trait::async_trait;
use chacha20poly1305::XChaCha20Poly1305;
use chacha20poly1305::aead::{Aead as _, KeyInit, Payload};
use ed25519_dalek::{Signer as _, SigningKey};
use hkdf::Hkdf;
use rustdrive_application::AppError;
use rustdrive_application::ports::Kms;
use rustdrive_application::ports::kms::{KeyMaterial, KmsKeyId};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::error::{SetupError, integrity};

const SECRET_LEN: usize = 32;
const NONCE_LEN: usize = 24;
const WRAP_VERSION: u8 = 1;
const HKDF_SALT: &[u8] = b"rustdrive/v1/kms/local-file";
const WRAP_INFO: &[u8] = b"wrap:";
const SIGN_INFO: &[u8] = b"sign:";
const WRAP_AAD: &[u8] = b"rustdrive/v1/kms/local-file/wrap:";

/// A [`Kms`] backed by a master secret in a local file. Never use it in production: the
/// secret sits on the application host.
pub struct LocalFileKms {
    master: Zeroizing<[u8; SECRET_LEN]>,
}

impl fmt::Debug for LocalFileKms {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LocalFileKms(<redacted>)")
    }
}

impl LocalFileKms {
    /// Loads the master secret from `path`, refusing files that others may read or write.
    pub fn open(path: &Path) -> Result<Self, SetupError> {
        // Check and read through one handle, so the checks cover the file actually read.
        let mut file = File::open(path).map_err(|e| SetupError::io(path, &e))?;
        check_file(path, &file)?;
        let mut text = Zeroizing::new(String::new());
        file.read_to_string(&mut text)
            .map_err(|e| SetupError::io(path, &e))?;
        let mut master = Zeroizing::new([0u8; SECRET_LEN]);
        hex::decode_to_slice(text.trim_end(), master.as_mut()).map_err(|_| {
            SetupError::Malformed {
                path: path.to_owned(),
            }
        })?;
        Ok(Self { master })
    }

    /// Creates a new key file at `path` with mode `0600` and a fresh random secret, then opens
    /// it. Fails if the file already exists.
    pub fn generate(path: &Path) -> Result<Self, SetupError> {
        let mut secret = Zeroizing::new([0u8; SECRET_LEN]);
        getrandom::fill(secret.as_mut()).map_err(|_| SetupError::Random)?;
        let text = Zeroizing::new(format!("{}\n", hex::encode(secret.as_ref())));
        let mut file = create_private(path).map_err(|e| SetupError::io(path, &e))?;
        file.write_all(text.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|e| SetupError::io(path, &e))?;
        Self::open(path)
    }

    fn derive(&self, label: &[u8], key: &KmsKeyId) -> Zeroizing<[u8; SECRET_LEN]> {
        let info = [label, key.0.as_bytes()].concat();
        let mut out = Zeroizing::new([0u8; SECRET_LEN]);
        Hkdf::<Sha256>::new(Some(HKDF_SALT), self.master.as_ref())
            .expand(&info, out.as_mut())
            .expect("32 bytes is far below the HKDF-SHA256 output limit");
        out
    }

    fn cipher(&self, key: &KmsKeyId) -> XChaCha20Poly1305 {
        let derived = self.derive(WRAP_INFO, key);
        let bytes: &[u8; SECRET_LEN] = &derived;
        XChaCha20Poly1305::new(bytes.into())
    }

    fn signing_key(&self, key: &KmsKeyId) -> SigningKey {
        SigningKey::from_bytes(&self.derive(SIGN_INFO, key))
    }
}

fn aad(key: &KmsKeyId) -> Vec<u8> {
    [WRAP_AAD, key.0.as_bytes()].concat()
}

fn random_bytes(len: usize) -> Result<Vec<u8>, AppError> {
    let mut out = vec![0u8; len];
    getrandom::fill(&mut out).map_err(|e| AppError::internal(e.to_string()))?;
    Ok(out)
}

#[async_trait]
impl Kms for LocalFileKms {
    async fn wrap(&self, key: &KmsKeyId, plaintext: &KeyMaterial) -> Result<Vec<u8>, AppError> {
        let nonce = random_bytes(NONCE_LEN)?;
        let payload = Payload {
            msg: plaintext.expose(),
            aad: &aad(key),
        };
        let sealed = self
            .cipher(key)
            .encrypt(
                nonce.as_slice().try_into().expect("nonce length is fixed"),
                payload,
            )
            .map_err(|_| AppError::internal("wrapping failed"))?;
        let mut out = Vec::with_capacity(1 + NONCE_LEN + sealed.len());
        out.push(WRAP_VERSION);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&sealed);
        Ok(out)
    }

    async fn unwrap(&self, key: &KmsKeyId, wrapped: &[u8]) -> Result<KeyMaterial, AppError> {
        let Some((&WRAP_VERSION, rest)) = wrapped.split_first() else {
            return Err(integrity());
        };
        if rest.len() < NONCE_LEN {
            return Err(integrity());
        }
        let (nonce, sealed) = rest.split_at(NONCE_LEN);
        let payload = Payload {
            msg: sealed,
            aad: &aad(key),
        };
        let nonce = nonce.try_into().expect("nonce length checked above");
        let plain = self
            .cipher(key)
            .decrypt(nonce, payload)
            .map_err(|_| integrity())?;
        Ok(KeyMaterial::new(plain))
    }

    async fn random(&self, len: usize) -> Result<KeyMaterial, AppError> {
        random_bytes(len).map(KeyMaterial::new)
    }

    async fn sign(&self, key: &KmsKeyId, message: &[u8]) -> Result<Vec<u8>, AppError> {
        Ok(self.signing_key(key).sign(message).to_bytes().to_vec())
    }

    async fn public_key(&self, key: &KmsKeyId) -> Result<Vec<u8>, AppError> {
        Ok(self.signing_key(key).verifying_key().to_bytes().to_vec())
    }
}

#[cfg(unix)]
fn check_file(path: &Path, file: &File) -> Result<(), SetupError> {
    use std::os::unix::fs::PermissionsExt as _;
    let meta = file.metadata().map_err(|e| SetupError::io(path, &e))?;
    if !meta.is_file() {
        return Err(SetupError::NotAFile {
            path: path.to_owned(),
        });
    }
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(SetupError::Permissions {
            path: path.to_owned(),
            mode,
        });
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_file(path: &Path, file: &File) -> Result<(), SetupError> {
    let meta = file.metadata().map_err(|e| SetupError::io(path, &e))?;
    if meta.is_file() {
        Ok(())
    } else {
        Err(SetupError::NotAFile {
            path: path.to_owned(),
        })
    }
}

#[cfg(unix)]
fn create_private(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn create_private(path: &Path) -> std::io::Result<File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn write_key(path: &Path, text: &str, mode: u32) {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::write(path, text).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    const KEY_HEX: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

    #[cfg(unix)]
    #[test]
    fn refuses_a_key_file_others_can_read_or_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("master.key");
        for mode in [0o644, 0o640, 0o604, 0o620, 0o602, 0o660] {
            write_key(&path, KEY_HEX, mode);
            let err = LocalFileKms::open(&path).unwrap_err();
            assert!(
                matches!(err, SetupError::Permissions { mode: m, .. } if m == mode),
                "{mode:o}"
            );
        }
        for mode in [0o600, 0o400] {
            write_key(&path, KEY_HEX, mode);
            assert!(LocalFileKms::open(&path).is_ok(), "{mode:o}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_permission_error_names_any_access_by_others() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("master.key");
        write_key(&path, KEY_HEX, 0o620);
        let err = LocalFileKms::open(&path).unwrap_err();
        assert!(
            err.to_string().contains("accessible by other users"),
            "{err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn checks_apply_to_the_opened_handle_not_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("master.key");
        let swap = dir.path().join("swap.key");
        write_key(&path, KEY_HEX, 0o644);
        let file = File::open(&path).unwrap();
        // The path now names an owner-only file, but the open handle is still the wide one.
        write_key(&swap, KEY_HEX, 0o600);
        std::fs::rename(&swap, &path).unwrap();
        assert!(matches!(
            check_file(&path, &file),
            Err(SetupError::Permissions { mode: 0o644, .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn refuses_malformed_key_files_without_quoting_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("master.key");
        for text in [
            "",
            "abcd",
            &KEY_HEX[..62],
            &format!("{KEY_HEX}00"),
            &KEY_HEX.replace('0', "g"),
        ] {
            write_key(&path, text, 0o600);
            let err = LocalFileKms::open(&path).unwrap_err();
            assert!(matches!(err, SetupError::Malformed { .. }));
            assert!(!err.to_string().contains("0102030405"));
        }
        write_key(&path, &format!("{KEY_HEX}\n"), 0o600);
        assert!(LocalFileKms::open(&path).is_ok());
    }

    #[test]
    fn refuses_missing_files_and_directories() {
        let dir = tempfile::tempdir().unwrap();
        let missing = LocalFileKms::open(&dir.path().join("absent")).unwrap_err();
        assert!(matches!(
            missing,
            SetupError::Io {
                kind: std::io::ErrorKind::NotFound,
                ..
            }
        ));
        let not_file = LocalFileKms::open(dir.path()).unwrap_err();
        assert!(matches!(not_file, SetupError::NotAFile { .. }));
    }

    #[cfg(unix)]
    #[test]
    fn generate_creates_an_owner_only_file_and_never_overwrites() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("master.key");
        LocalFileKms::generate(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let again = LocalFileKms::generate(&path).unwrap_err();
        assert!(matches!(
            again,
            SetupError::Io {
                kind: std::io::ErrorKind::AlreadyExists,
                ..
            }
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_same_file_gives_the_same_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("master.key");
        write_key(&path, KEY_HEX, 0o600);
        let key = KmsKeyId("master".into());
        let first = LocalFileKms::open(&path).unwrap();
        let wrapped = first
            .wrap(&key, &KeyMaterial::new(vec![9; 32]))
            .await
            .unwrap();
        let second = LocalFileKms::open(&path).unwrap();
        assert_eq!(
            second.unwrap(&key, &wrapped).await.unwrap().expose(),
            &[9; 32]
        );
        assert_eq!(
            first.public_key(&key).await.unwrap(),
            second.public_key(&key).await.unwrap()
        );
    }

    #[test]
    fn debug_never_shows_the_secret() {
        let kms = LocalFileKms {
            master: Zeroizing::new([0xAB; SECRET_LEN]),
        };
        assert_eq!(format!("{kms:?}"), "LocalFileKms(<redacted>)");
    }
}
