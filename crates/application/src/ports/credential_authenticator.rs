//! Authenticates S3 and WebDAV requests by credential (design D-4a.1, decisions C2, C4, C5 and
//! C12 of D-4a.6).
//!
//! Both answers are a [`Principal`]: the caller's [`crate::RequestContext`] (tenant and subject
//! from the credential, roles from the `RoleDirectory`) and the credential's scope. The
//! implementation caches verified credentials per node, evicts them on `access_key.revoked`,
//! counts failures in the shared `RateLimiter` and updates `last_used_at` at most once a
//! minute. It is held by the S3 and WebDAV interfaces, not by `Services`.
//!
//! Errors: an unknown, revoked or expired credential, or a wrong password, is
//! `unauthenticated`; too many failures `rate_limited`; an unreachable role directory or
//! database `unavailable`.

use std::fmt;
use std::net::IpAddr;

use async_trait::async_trait;
use rustdrive_domain::CredentialSecret;

use crate::credentials::Principal;
use crate::error::AppError;

/// What a request presented, before anything is verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Presented {
    /// The key ID as sent (S3 access key ID, WebDAV Basic username); possibly malformed.
    pub key_id: String,
    /// The client address (through `api.trusted_proxies`), for the per-IP failure limit.
    /// `None` until the interfaces resolve it: W2-S3-READ and W2-DAV fill it in from the peer
    /// address and `X-Forwarded-For` with the API's `client_ip` rules.
    pub client_ip: Option<IpAddr>,
}

#[async_trait]
pub trait CredentialAuthenticator: Send + Sync + fmt::Debug {
    /// The secret of an active S3 access key, for the `SigV4` check that s3s runs.
    async fn s3_secret(&self, presented: &Presented) -> Result<CredentialSecret, AppError>;

    /// Counts a failed S3 authentication of `presented` (decision C5): s3s compares the
    /// signature itself after [`Self::s3_secret`], so the gateway reports a
    /// `SignatureDoesNotMatch` answer here. A later [`Self::s3_secret`] over the limit is
    /// `rate_limited`. Unknown keys need no report: [`Self::s3_secret`] counts them.
    async fn s3_signature_failed(&self, presented: &Presented) -> Result<(), AppError>;

    /// The principal of an S3 access key whose signature was verified.
    async fn s3_principal(&self, presented: &Presented) -> Result<Principal, AppError>;

    /// Checks a WebDAV app password (HTTP Basic: the key ID and the password).
    async fn basic(
        &self,
        presented: &Presented,
        password: &CredentialSecret,
    ) -> Result<Principal, AppError>;
}
