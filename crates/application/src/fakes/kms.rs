use std::sync::atomic::{AtomicU8, Ordering};

use async_trait::async_trait;

use crate::error::{AppError, ErrorCode};
use crate::ports::Kms;
use crate::ports::kms::{KeyMaterial, KmsKeyId};

/// A reversible, keyless stand-in. Wrapped bytes are `"fake:<key>:" ‖ (plaintext XOR 0x5A)`;
/// signatures are `"sig:<key>:" ‖ message`. Never secure; only for tests.
#[derive(Debug, Clone, Copy, Default)]
pub struct FakeKms;

static RANDOM: AtomicU8 = AtomicU8::new(1);

fn prefix(tag: &str, key: &KmsKeyId) -> Vec<u8> {
    format!("{tag}:{}:", key.0).into_bytes()
}

#[async_trait]
impl Kms for FakeKms {
    async fn wrap(&self, key: &KmsKeyId, plaintext: &KeyMaterial) -> Result<Vec<u8>, AppError> {
        let mut out = prefix("fake", key);
        out.extend(plaintext.expose().iter().map(|b| b ^ 0x5A));
        Ok(out)
    }

    async fn unwrap(&self, key: &KmsKeyId, wrapped: &[u8]) -> Result<KeyMaterial, AppError> {
        let body = wrapped
            .strip_prefix(prefix("fake", key).as_slice())
            .ok_or_else(|| AppError::new(ErrorCode::Integrity, "wrapped key does not verify"))?;
        Ok(KeyMaterial::new(body.iter().map(|b| b ^ 0x5A).collect()))
    }

    async fn random(&self, len: usize) -> Result<KeyMaterial, AppError> {
        let seed = RANDOM.fetch_add(1, Ordering::SeqCst);
        Ok(KeyMaterial::new(vec![seed; len]))
    }

    async fn sign(&self, key: &KmsKeyId, message: &[u8]) -> Result<Vec<u8>, AppError> {
        let mut out = prefix("sig", key);
        out.extend_from_slice(message);
        Ok(out)
    }

    async fn public_key(&self, key: &KmsKeyId) -> Result<Vec<u8>, AppError> {
        Ok(key.0.as_bytes().to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn wrap_round_trips_and_detects_the_wrong_key() {
        let kms = FakeKms;
        let key = KmsKeyId("master".into());
        let wrapped = kms
            .wrap(&key, &KeyMaterial::new(vec![7; 32]))
            .await
            .unwrap();
        assert_eq!(kms.unwrap(&key, &wrapped).await.unwrap().expose(), &[7; 32]);
        let other = KmsKeyId("other".into());
        let err = kms.unwrap(&other, &wrapped).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Integrity);
    }
}
