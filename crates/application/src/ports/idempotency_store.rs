//! Stored responses of JSON create requests sent with `Idempotency-Key` (decision A14: at most
//! 64 KiB; uploads and streaming POSTs are never stored). Reached through
//! [`crate::uow::Tx::idempotency`].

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
    pub body: Vec<u8>,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
}

impl fmt::Debug for StoredResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredResponse")
            .field("status", &self.status)
            .field("body_len", &self.body.len())
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

#[async_trait]
pub trait IdempotencyStore: Send {
    /// The stored response for `key`, unless expired at `now`.
    async fn get(
        &mut self,
        key: &IdempotencyKey,
        now: Timestamp,
    ) -> Result<Option<StoredResponse>, AppError>;

    /// Stores a response. Fails with `conflict` if the key is already stored (a concurrent
    /// retry won) and with `payload_too_large` above [`MAX_STORED_BODY`].
    async fn put(
        &mut self,
        key: &IdempotencyKey,
        response: &StoredResponse,
    ) -> Result<(), AppError>;

    /// Deletes up to `limit` expired keys in any tenant; returns how many.
    async fn purge_expired(&mut self, now: Timestamp, limit: u32) -> Result<u64, AppError>;
}
