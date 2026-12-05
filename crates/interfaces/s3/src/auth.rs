//! `SigV4` through the credential authenticator (task 2.1, decisions C2, C4 and C5 of D-4a.6).
//!
//! s3s verifies the signature with the secret [`CredentialAuth`] returns; an operation then
//! turns the verified access key into a [`Principal`] with [`principal`]. Unsigned requests never
//! get this far: s3s refuses them with `403 AccessDenied` once an `S3Auth` is set.
//!
//! W2-S3-READ owns this file (the client address for the failure limits, request IDs).

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use rustdrive_application::credentials::Principal;
use rustdrive_application::ports::{CredentialAuthenticator, Presented};
use s3s::auth::{S3Auth, SecretKey};
use s3s::{S3Request, S3Result, s3_error};

use crate::service::{S3Gateway, s3_error};

/// The `S3Auth` of the gateway: secrets come from the [`CredentialAuthenticator`].
#[derive(Clone)]
pub struct CredentialAuth {
    credentials: Arc<dyn CredentialAuthenticator>,
}

impl fmt::Debug for CredentialAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialAuth").finish_non_exhaustive()
    }
}

impl CredentialAuth {
    pub fn new(credentials: Arc<dyn CredentialAuthenticator>) -> Self {
        Self { credentials }
    }
}

fn presented(access_key: &str) -> Presented {
    Presented {
        key_id: access_key.to_owned(),
        client_ip: None,
    }
}

#[async_trait]
impl S3Auth for CredentialAuth {
    async fn get_secret_key(&self, access_key: &str) -> S3Result<SecretKey> {
        let secret = self
            .credentials
            .s3_secret(&presented(access_key))
            .await
            .map_err(|err| s3_error(&err))?;
        Ok(SecretKey::from(secret.expose()))
    }
}

/// The principal of the request's verified access key.
pub async fn principal<T>(gateway: &S3Gateway, req: &S3Request<T>) -> S3Result<Principal> {
    let credentials = req
        .credentials
        .as_ref()
        .ok_or_else(|| s3_error!(AccessDenied))?;
    gateway
        .credentials
        .s3_principal(&presented(&credentials.access_key))
        .await
        .map_err(|err| s3_error(&err))
}
