//! The KMS (`kms.backend`): `local-file` or `vault-transit` from `rustdrive-kms`.
//!
//! An unusable KMS configuration (missing key file, file readable by others, no Vault address
//! or token) does not stop the process: it is logged once at startup, and every KMS call then
//! answers 503 `unavailable`, like a dependency that is down.

use std::sync::Arc;

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::Kms;
use rustdrive_application::ports::kms::{KeyMaterial, KmsKeyId};
use rustdrive_kms::{LocalFileKms, SetupError, VaultSettings, VaultTransitKms};

use crate::config::{Config, KmsBackend, KmsConfig};

pub fn kms(config: &Config) -> Arc<dyn Kms> {
    match build(&config.kms) {
        Ok(kms) => kms,
        Err(err) => {
            tracing::error!(error = %err, "the KMS is not usable; KMS calls will answer 503");
            Arc::new(UnusableKms)
        }
    }
}

fn build(config: &KmsConfig) -> Result<Arc<dyn Kms>, SetupError> {
    match config.backend {
        KmsBackend::LocalFile => {
            let path = config
                .local_key_file
                .as_deref()
                .ok_or(SetupError::Missing {
                    key: "kms.local_key_file",
                })?;
            Ok(Arc::new(LocalFileKms::open(path)?))
        }
        KmsBackend::VaultTransit => {
            let missing = |key| SetupError::Missing { key };
            let settings = VaultSettings {
                addr: config.vault_addr.clone().ok_or(missing("kms.vault_addr"))?,
                mount: config.vault_mount.clone(),
                token: config
                    .vault_token
                    .clone()
                    .ok_or(missing("kms.vault_token"))?,
            };
            Ok(Arc::new(VaultTransitKms::new(&settings)?))
        }
    }
}

/// Stands in for a KMS whose configuration is unusable.
#[derive(Debug)]
struct UnusableKms;

fn unusable() -> AppError {
    AppError::unavailable("the KMS is unavailable")
}

#[async_trait]
impl Kms for UnusableKms {
    async fn wrap(&self, _key: &KmsKeyId, _plaintext: &KeyMaterial) -> Result<Vec<u8>, AppError> {
        Err(unusable())
    }

    async fn unwrap(&self, _key: &KmsKeyId, _wrapped: &[u8]) -> Result<KeyMaterial, AppError> {
        Err(unusable())
    }

    async fn random(&self, _len: usize) -> Result<KeyMaterial, AppError> {
        Err(unusable())
    }

    async fn sign(&self, _key: &KmsKeyId, _message: &[u8]) -> Result<Vec<u8>, AppError> {
        Err(unusable())
    }

    async fn public_key(&self, _key: &KmsKeyId) -> Result<Vec<u8>, AppError> {
        Err(unusable())
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_application::ErrorCode;
    use secrecy::SecretString;

    use super::*;

    fn key() -> KmsKeyId {
        KmsKeyId("rustdrive-master".into())
    }

    #[tokio::test]
    async fn local_file_wires_a_working_kms() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("master.key");
        LocalFileKms::generate(&path).unwrap();
        let mut config = Config::default();
        config.kms.local_key_file = Some(path);
        let kms = kms(&config);
        let secret = KeyMaterial::new(vec![3; 32]);
        let wrapped = kms.wrap(&key(), &secret).await.unwrap();
        assert_eq!(kms.unwrap(&key(), &wrapped).await.unwrap(), secret);
    }

    #[tokio::test]
    async fn an_unusable_configuration_answers_unavailable() {
        let kms = kms(&Config::default());
        let err = kms.random(32).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unavailable);
    }

    #[test]
    fn each_backend_names_its_missing_setting() {
        let mut config = KmsConfig::default();
        let err = build(&config).unwrap_err();
        assert!(err.to_string().contains("kms.local_key_file"), "{err}");

        config.backend = KmsBackend::VaultTransit;
        let err = build(&config).unwrap_err();
        assert!(err.to_string().contains("kms.vault_addr"), "{err}");
        config.vault_addr = Some("http://127.0.0.1:28200".into());
        let err = build(&config).unwrap_err();
        assert!(err.to_string().contains("kms.vault_token"), "{err}");
        config.vault_token = Some(SecretString::from("t".to_owned()));
        assert!(build(&config).is_ok());
    }
}
