//! The credential authenticator of the s3 and dav roles (decisions C2, C4 and C5 of D-4a.6):
//! the `CredentialStore` adapter, the `RoleDirectory` (Pyloros role lookup), the per-node cache
//! evicted on `access_key.revoked`, and the failure limits.
//!
//! Placeholder until W2-CREDS: every credential answers 503 `unavailable`, so S3 and WebDAV
//! requests fail closed instead of being authenticated without a credential store.

use std::sync::Arc;

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::credentials::Principal;
use rustdrive_application::ports::{CredentialAuthenticator, Presented};
use rustdrive_domain::CredentialSecret;
use rustdrive_postgres::Database;

use super::unavailable_in_build;
use crate::config::Config;

pub fn authenticator(_config: &Config, _db: &Database) -> Arc<dyn CredentialAuthenticator> {
    Arc::new(PendingCredentials)
}

#[derive(Debug)]
struct PendingCredentials;

fn pending() -> AppError {
    unavailable_in_build("access-key authentication")
}

#[async_trait]
impl CredentialAuthenticator for PendingCredentials {
    async fn s3_secret(&self, _presented: &Presented) -> Result<CredentialSecret, AppError> {
        Err(pending())
    }

    /// Nothing to count: no secret is ever handed out, so no signature can be compared.
    async fn s3_signature_failed(&self, _presented: &Presented) -> Result<(), AppError> {
        Ok(())
    }

    async fn s3_principal(&self, _presented: &Presented) -> Result<Principal, AppError> {
        Err(pending())
    }

    async fn basic(
        &self,
        _presented: &Presented,
        _password: &CredentialSecret,
    ) -> Result<Principal, AppError> {
        Err(pending())
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_application::ErrorCode;

    use super::*;

    #[tokio::test]
    async fn every_credential_fails_closed_until_the_store_lands() {
        let presented = Presented {
            key_id: "RDKABCDEFGHIJKLMNOPQ".into(),
            client_ip: None,
        };
        let auth = PendingCredentials;
        let password = CredentialSecret::presented("x");
        let codes = [
            auth.s3_secret(&presented).await.unwrap_err().code(),
            auth.s3_principal(&presented).await.unwrap_err().code(),
            auth.basic(&presented, &password).await.unwrap_err().code(),
        ];
        assert_eq!(codes, [ErrorCode::Unavailable; 3]);
    }
}
