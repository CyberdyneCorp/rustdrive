use std::collections::BTreeMap;
use std::sync::Mutex;

use async_trait::async_trait;
use rustdrive_domain::{CredentialSecret, KeyId};

use crate::credentials::Principal;
use crate::error::{AppError, ErrorCode};
use crate::ports::{CredentialAuthenticator, Presented};

/// Authenticates the credentials [`Self::issue`]d to it, in memory. The S3 and WebDAV
/// interfaces test against it until the real authenticator (W2-CREDS) is wired.
#[derive(Debug, Default)]
pub struct FakeCredentialAuthenticator {
    issued: Mutex<BTreeMap<KeyId, (CredentialSecret, Principal)>>,
    signature_failures: Mutex<Vec<Presented>>,
}

impl FakeCredentialAuthenticator {
    /// Makes `secret` authenticate as `principal` under `principal.key_id`.
    pub fn issue(&self, principal: Principal, secret: CredentialSecret) {
        let mut issued = self
            .issued
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        issued.insert(principal.key_id.clone(), (secret, principal));
    }

    /// Forgets the credential, as a revocation would.
    pub fn revoke(&self, key: &KeyId) {
        let mut issued = self
            .issued
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        issued.remove(key);
    }

    /// The S3 signature failures reported so far, oldest first.
    pub fn signature_failures(&self) -> Vec<Presented> {
        self.signature_failures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn lookup(&self, presented: &Presented) -> Result<(CredentialSecret, Principal), AppError> {
        let issued = self
            .issued
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        KeyId::parse(presented.key_id.as_str())
            .ok()
            .and_then(|key| issued.get(&key).cloned())
            .ok_or_else(refused)
    }
}

fn refused() -> AppError {
    AppError::new(ErrorCode::Unauthenticated, "the credential is not valid")
}

#[async_trait]
impl CredentialAuthenticator for FakeCredentialAuthenticator {
    async fn s3_secret(&self, presented: &Presented) -> Result<CredentialSecret, AppError> {
        Ok(self.lookup(presented)?.0)
    }

    async fn s3_signature_failed(&self, presented: &Presented) -> Result<(), AppError> {
        self.signature_failures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(presented.clone());
        Ok(())
    }

    async fn s3_principal(&self, presented: &Presented) -> Result<Principal, AppError> {
        Ok(self.lookup(presented)?.1)
    }

    async fn basic(
        &self,
        presented: &Presented,
        password: &CredentialSecret,
    ) -> Result<Principal, AppError> {
        let (secret, principal) = self.lookup(presented)?;
        if secret.expose() == password.expose() {
            Ok(principal)
        } else {
            Err(refused())
        }
    }
}
