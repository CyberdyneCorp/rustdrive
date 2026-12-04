use std::collections::HashMap;

use async_trait::async_trait;
use rustdrive_domain::Timestamp;

use super::FakeTx;
use crate::error::{AppError, ErrorCode};
use crate::ports::IdempotencyStore;
use crate::ports::idempotency_store::{
    Claim, ClaimRequest, IdempotencyKey, MAX_STORED_BODY, StoredResponse,
};

#[derive(Debug, Clone, Default)]
pub struct IdempotencyTable {
    /// Finished responses.
    pub entries: HashMap<IdempotencyKey, StoredResponse>,
    /// Claims in flight.
    pub claims: HashMap<IdempotencyKey, ClaimRequest>,
}

impl IdempotencyTable {
    fn live_claim(&self, key: &IdempotencyKey, now: Timestamp) -> Option<&ClaimRequest> {
        self.claims.get(key).filter(|c| c.lease_expires_at > now)
    }

    fn live_entry(&self, key: &IdempotencyKey, now: Timestamp) -> Option<&StoredResponse> {
        self.entries.get(key).filter(|r| r.expires_at > now)
    }
}

#[async_trait]
impl IdempotencyStore for FakeTx {
    async fn get(
        &mut self,
        key: &IdempotencyKey,
        now: Timestamp,
    ) -> Result<Option<StoredResponse>, AppError> {
        Ok(self.state().idempotency.live_entry(key, now).cloned())
    }

    async fn claim(
        &mut self,
        key: &IdempotencyKey,
        request: &ClaimRequest,
    ) -> Result<Claim, AppError> {
        let table = &mut self.state().idempotency;
        if let Some(done) = table.live_entry(key, request.now) {
            return Ok(Claim::Done(done.clone()));
        }
        if let Some(claim) = table.live_claim(key, request.now) {
            let request_hash = claim.request_hash.clone();
            return Ok(Claim::InFlight { request_hash });
        }
        table.entries.remove(key);
        table.claims.insert(key.clone(), request.clone());
        Ok(Claim::Acquired)
    }

    async fn complete(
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
        let table = &mut self.state().idempotency;
        let held = table
            .claims
            .get(key)
            .is_some_and(|c| c.request_hash == response.request_hash);
        if !held {
            return Err(AppError::conflict("no idempotency claim in flight"));
        }
        table.claims.remove(key);
        table.entries.insert(key.clone(), response.clone());
        Ok(())
    }

    async fn release(&mut self, key: &IdempotencyKey, request_hash: &[u8]) -> Result<(), AppError> {
        let claims = &mut self.state().idempotency.claims;
        if claims
            .get(key)
            .is_some_and(|c| c.request_hash == request_hash)
        {
            claims.remove(key);
        }
        Ok(())
    }

    async fn purge_expired(&mut self, now: Timestamp, limit: u32) -> Result<u64, AppError> {
        let table = &mut self.state().idempotency;
        let mut budget = limit as usize;
        let entries = purge(&mut table.entries, budget, |r| r.expires_at <= now);
        budget -= entries;
        let claims = purge(&mut table.claims, budget, |c| c.lease_expires_at <= now);
        Ok((entries + claims) as u64)
    }
}

/// Removes up to `limit` values matching `expired`; returns how many.
fn purge<V>(
    map: &mut HashMap<IdempotencyKey, V>,
    limit: usize,
    expired: impl Fn(&V) -> bool,
) -> usize {
    let doomed: Vec<IdempotencyKey> = map
        .iter()
        .filter(|(_, v)| expired(v))
        .take(limit)
        .map(|(k, _)| k.clone())
        .collect();
    for k in &doomed {
        map.remove(k);
    }
    doomed.len()
}
