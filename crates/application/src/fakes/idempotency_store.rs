use std::collections::HashMap;

use async_trait::async_trait;
use rustdrive_domain::Timestamp;

use super::FakeTx;
use crate::error::{AppError, ErrorCode};
use crate::ports::IdempotencyStore;
use crate::ports::idempotency_store::{IdempotencyKey, MAX_STORED_BODY, StoredResponse};

#[derive(Debug, Clone, Default)]
pub struct IdempotencyTable {
    pub entries: HashMap<IdempotencyKey, StoredResponse>,
}

#[async_trait]
impl IdempotencyStore for FakeTx {
    async fn get(
        &mut self,
        key: &IdempotencyKey,
        now: Timestamp,
    ) -> Result<Option<StoredResponse>, AppError> {
        let entries = &self.state().idempotency.entries;
        Ok(entries.get(key).filter(|r| r.expires_at > now).cloned())
    }

    async fn put(
        &mut self,
        key: &IdempotencyKey,
        response: &StoredResponse,
    ) -> Result<(), AppError> {
        if response.body.len() > MAX_STORED_BODY {
            return Err(AppError::new(
                ErrorCode::PayloadTooLarge,
                "response too large to store",
            ));
        }
        let now = self.now();
        let entries = &mut self.state().idempotency.entries;
        if entries.get(key).is_some_and(|r| r.expires_at > now) {
            return Err(AppError::conflict("idempotency key already stored"));
        }
        entries.insert(key.clone(), response.clone());
        Ok(())
    }

    async fn purge_expired(&mut self, now: Timestamp, limit: u32) -> Result<u64, AppError> {
        let entries = &mut self.state().idempotency.entries;
        let doomed: Vec<IdempotencyKey> = entries
            .iter()
            .filter(|(_, r)| r.expires_at <= now)
            .take(limit as usize)
            .map(|(k, _)| k.clone())
            .collect();
        for k in &doomed {
            entries.remove(k);
        }
        Ok(doomed.len() as u64)
    }
}
