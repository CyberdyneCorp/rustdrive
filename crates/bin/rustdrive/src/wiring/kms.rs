//! The KMS (`kms.backend`). Placeholder until the `vault-transit` and `local-file` adapters
//! land in `rustdrive-kms` (task 3.1, W2-KMS).

use std::sync::Arc;

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::Kms;
use rustdrive_application::ports::kms::{KeyMaterial, KmsKeyId};

use super::not_wired;
use crate::config::Config;

pub fn kms(_config: &Config) -> Arc<dyn Kms> {
    Arc::new(PendingKms)
}

#[derive(Debug)]
struct PendingKms;

#[async_trait]
impl Kms for PendingKms {
    async fn wrap(&self, _key: &KmsKeyId, _plaintext: &KeyMaterial) -> Result<Vec<u8>, AppError> {
        Err(not_wired("the KMS"))
    }

    async fn unwrap(&self, _key: &KmsKeyId, _wrapped: &[u8]) -> Result<KeyMaterial, AppError> {
        Err(not_wired("the KMS"))
    }

    async fn random(&self, _len: usize) -> Result<KeyMaterial, AppError> {
        Err(not_wired("the KMS"))
    }

    async fn sign(&self, _key: &KmsKeyId, _message: &[u8]) -> Result<Vec<u8>, AppError> {
        Err(not_wired("the KMS"))
    }

    async fn public_key(&self, _key: &KmsKeyId) -> Result<Vec<u8>, AppError> {
        Err(not_wired("the KMS"))
    }
}
