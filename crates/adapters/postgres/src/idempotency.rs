//! `IdempotencyStore` (stub; owned by W2-CONV).

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::IdempotencyStore;
use rustdrive_application::ports::idempotency_store::{IdempotencyKey, StoredResponse};
use rustdrive_domain::Timestamp;

use crate::error::pending;
use crate::tx::PgTx;

#[async_trait]
impl IdempotencyStore for PgTx {
    async fn get(
        &mut self,
        _key: &IdempotencyKey,
        _now: Timestamp,
    ) -> Result<Option<StoredResponse>, AppError> {
        Err(pending("IdempotencyStore::get"))
    }

    async fn put(
        &mut self,
        _key: &IdempotencyKey,
        _response: &StoredResponse,
    ) -> Result<(), AppError> {
        Err(pending("IdempotencyStore::put"))
    }

    async fn purge_expired(&mut self, _now: Timestamp, _limit: u32) -> Result<u64, AppError> {
        Err(pending("IdempotencyStore::purge_expired"))
    }
}
