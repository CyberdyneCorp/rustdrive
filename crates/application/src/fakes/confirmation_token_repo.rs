use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{ConfirmationToken, Timestamp, TokenHash};

use super::FakeTx;
use crate::error::AppError;
use crate::ports::ConfirmationTokenRepo;

/// Tokens by their hash, as Postgres stores them: the token itself is never kept.
#[derive(Debug, Clone, Default)]
pub struct ConfirmationTokenTable {
    pub tokens: BTreeMap<[u8; 32], ConfirmationToken>,
}

#[async_trait]
impl ConfirmationTokenRepo for FakeTx {
    async fn insert(&mut self, token: &ConfirmationToken) -> Result<(), AppError> {
        let table = &mut self.state().confirmation_tokens.tokens;
        if table.contains_key(&token.token_hash.0) {
            return Err(AppError::conflict("duplicate confirmation token"));
        }
        table.insert(token.token_hash.0, token.clone());
        Ok(())
    }

    async fn get_for_update(
        &mut self,
        hash: &TokenHash,
    ) -> Result<Option<ConfirmationToken>, AppError> {
        Ok(self
            .state()
            .confirmation_tokens
            .tokens
            .get(&hash.0)
            .cloned())
    }

    async fn mark_used(&mut self, hash: &TokenHash, at: Timestamp) -> Result<bool, AppError> {
        let table = &mut self.state().confirmation_tokens.tokens;
        match table.get_mut(&hash.0) {
            Some(token) if token.used_at.is_none() => {
                token.used_at = Some(at);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn purge_expired(&mut self, before: Timestamp, limit: u32) -> Result<u64, AppError> {
        let table = &mut self.state().confirmation_tokens.tokens;
        let expired: Vec<[u8; 32]> = table
            .iter()
            .filter(|(_, t)| t.expires_at < before)
            .map(|(hash, _)| *hash)
            .take(limit as usize)
            .collect();
        for hash in &expired {
            table.remove(hash);
        }
        Ok(expired.len() as u64)
    }
}
