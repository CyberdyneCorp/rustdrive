//! Stored responses of JSON create requests sent with `Idempotency-Key` (decision A14: at most
//! 64 KiB; uploads and streaming POSTs are never stored). Reached through
//! [`crate::uow::Tx::idempotency`].
//!
//! A request first [claims](IdempotencyStore::claim) its key, reserving it before the handler
//! runs, so a retry that arrives while the first request is still running cannot repeat the
//! effect. The holder then [completes](IdempotencyStore::complete) the claim with the response,
//! or [releases](IdempotencyStore::release) it when there is nothing to store (an error, a
//! response too large). Each step commits on its own so that other requests see it.

use std::fmt;

use async_trait::async_trait;
use rustdrive_domain::{SubjectId, TenantId, Timestamp};

use crate::error::AppError;

/// Largest response body stored.
pub const MAX_STORED_BODY: usize = 64 * 1024;

/// Keys are scoped to caller and tenant: two users never see each other's responses.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IdempotencyKey {
    pub tenant: TenantId,
    pub actor: SubjectId,
    pub key: String,
}

#[derive(Clone, PartialEq, Eq)]
pub struct StoredResponse {
    /// Hash of method, path and body: the same key with another request is rejected (422).
    pub request_hash: Vec<u8>,
    pub status: u16,
    pub content_type: String,
    /// Response headers replayed with the body (`ETag`, `Location`, ...): name and value.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
}

impl fmt::Debug for StoredResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredResponse")
            .field("status", &self.status)
            .field("headers", &self.headers)
            .field("body_len", &self.body.len())
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// A request reserving a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimRequest {
    pub request_hash: Vec<u8>,
    pub now: Timestamp,
    /// When the claim lapses if it is neither completed nor released (the request crashed).
    pub lease_expires_at: Timestamp,
}

/// The outcome of [`IdempotencyStore::claim`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claim {
    /// The key was free (or expired): the caller holds it and runs the request.
    Acquired,
    /// Another request holds the key and has not finished yet.
    InFlight { request_hash: Vec<u8> },
    /// The key holds a finished response.
    Done(StoredResponse),
}

#[async_trait]
pub trait IdempotencyStore: Send {
    /// The finished response for `key`, unless expired at `now`. Claims in flight are `None`.
    async fn get(
        &mut self,
        key: &IdempotencyKey,
        now: Timestamp,
    ) -> Result<Option<StoredResponse>, AppError>;

    /// Reserves `key`, unless a live entry holds it (a finished response, or a claim whose
    /// lease has not lapsed): that entry is returned instead.
    async fn claim(
        &mut self,
        key: &IdempotencyKey,
        request: &ClaimRequest,
    ) -> Result<Claim, AppError>;

    /// Stores the response of the claim in flight with the same request hash. Fails with
    /// `conflict` without such a claim, and with `payload_too_large` above [`MAX_STORED_BODY`].
    async fn complete(
        &mut self,
        key: &IdempotencyKey,
        response: &StoredResponse,
    ) -> Result<(), AppError>;

    /// Drops the claim in flight with `request_hash`, so the request may be retried. A
    /// finished response is left alone.
    async fn release(&mut self, key: &IdempotencyKey, request_hash: &[u8]) -> Result<(), AppError>;

    /// Deletes up to `limit` expired keys (finished or lapsed claims) in any tenant; returns
    /// how many.
    async fn purge_expired(&mut self, now: Timestamp, limit: u32) -> Result<u64, AppError>;
}
