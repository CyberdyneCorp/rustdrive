//! Two-step confirmation of permanent or public actions (phase 6, decision C8, task 3.2).
//!
//! An Arweave archive (`arweave.archive`) or a site publish (`site.publish`) first answers a
//! preview with a token from [`Confirmations::issue`]; the confirming request presents it to
//! [`Confirmations::redeem`] in the transaction that does the work. A token is 32 bytes from
//! `Kms::random`, base64url without padding; only its SHA-256 is stored, with the actor, the
//! action, the target and the SHA-256 of the canonical (RFC 8785) JSON of the request
//! parameters and the previewed figures. It is single-use and expires after
//! `publishing.confirmation_ttl_seconds` (600). A token that is reused, expired, malformed,
//! unknown or bound to another tenant, actor, action, target or parameters is 409
//! `confirmation_invalid`, and nothing is marked or done.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rustdrive_domain::{
    Confirmation, ConfirmationAction, ConfirmationToken, Timestamp, TokenHash, Winston,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::context::RequestContext;
use crate::error::AppError;
use crate::jobs::SingletonTask;
use crate::ports::Clock;
use crate::ports::singleton_lock::SingletonGuard;
use crate::uow::{Tx, UnitOfWork};
use crate::usecases::Services;

/// Bytes of randomness in a token.
pub const TOKEN_BYTES: usize = 32;

/// How long expired tokens are kept before `confirmations.purge` deletes them.
pub const PURGE_AFTER: Duration = Duration::from_hours(24);

/// What a token confirms: the action, its target (a file or folder ID) and the parameters
/// that the preview showed, cost or file count included.
#[derive(Debug, Clone, Copy)]
pub struct ConfirmRequest<'a> {
    pub action: ConfirmationAction,
    pub target: Uuid,
    pub params: &'a serde_json::Value,
}

/// A freshly issued token: the only copy of the secret. Its `Debug` leaves the token out.
#[derive(Clone, PartialEq, Eq)]
pub struct IssuedToken {
    pub token: String,
    pub expires_at: Timestamp,
}

impl std::fmt::Debug for IssuedToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssuedToken")
            .field("token", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Issues and redeems confirmation tokens with one lifetime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Confirmations {
    ttl: Duration,
}

impl Default for Confirmations {
    fn default() -> Self {
        Self::new(Self::DEFAULT_TTL)
    }
}

impl Confirmations {
    /// `publishing.confirmation_ttl_seconds` when unset: ten minutes.
    pub const DEFAULT_TTL: Duration = Duration::from_secs(600);

    pub fn new(ttl: Duration) -> Self {
        Self { ttl }
    }

    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    /// Stores a new token for `request` by the caller and returns it.
    pub async fn issue(
        &self,
        services: &Services,
        ctx: &RequestContext,
        request: &ConfirmRequest<'_>,
    ) -> Result<IssuedToken, AppError> {
        self.issue_with_cost(services, ctx, request, None).await
    }

    /// [`Self::issue`] for a preview that shows `cost`: the token keeps it, and
    /// [`Self::redeem_priced`] returns it, so the confirmation reserves what the user saw
    /// even if the price moved since.
    pub async fn issue_priced(
        &self,
        services: &Services,
        ctx: &RequestContext,
        request: &ConfirmRequest<'_>,
        cost: Winston,
    ) -> Result<IssuedToken, AppError> {
        self.issue_with_cost(services, ctx, request, Some(cost))
            .await
    }

    async fn issue_with_cost(
        &self,
        services: &Services,
        ctx: &RequestContext,
        request: &ConfirmRequest<'_>,
        cost: Option<Winston>,
    ) -> Result<IssuedToken, AppError> {
        let secret = services.kms.random(TOKEN_BYTES).await?;
        let now = services.clock.now();
        let ttl = time::Duration::try_from(self.ttl).map_err(AppError::internal)?;
        let stored = ConfirmationToken {
            token_hash: hash(secret.expose()),
            tenant: ctx.tenant,
            actor: ctx.subject.clone(),
            action: request.action,
            target: request.target,
            params_hash: params_hash(request.params)?,
            cost,
            expires_at: now + ttl,
            used_at: None,
        };
        let mut tx = services.uow.begin().await?;
        tx.confirmation_tokens().insert(&stored).await?;
        tx.commit().await?;
        Ok(IssuedToken {
            token: URL_SAFE_NO_PAD.encode(secret.expose()),
            expires_at: stored.expires_at,
        })
    }

    /// Checks `token` against `request` by the caller at `now` and marks it used in `tx`,
    /// which the caller commits with the work the token confirms. Any mismatch is
    /// `confirmation_invalid`, with the token left as it was.
    pub async fn redeem(
        tx: &mut dyn Tx,
        ctx: &RequestContext,
        now: Timestamp,
        token: &str,
        request: &ConfirmRequest<'_>,
    ) -> Result<(), AppError> {
        Self::redeem_priced(tx, ctx, now, token, request).await?;
        Ok(())
    }

    /// [`Self::redeem`], returning the cost the token was issued with by
    /// [`Self::issue_priced`] (`None` for a token without one).
    pub async fn redeem_priced(
        tx: &mut dyn Tx,
        ctx: &RequestContext,
        now: Timestamp,
        token: &str,
        request: &ConfirmRequest<'_>,
    ) -> Result<Option<Winston>, AppError> {
        let hash = decode(token).ok_or_else(AppError::confirmation_invalid)?;
        let stored = tx.confirmation_tokens().get_for_update(&hash).await?;
        let expected = Confirmation {
            tenant: ctx.tenant,
            actor: &ctx.subject,
            action: request.action,
            target: request.target,
            params_hash: params_hash(request.params)?,
        };
        let cost = match stored {
            Some(stored) if stored.confirms(&expected, now) => stored.cost,
            _ => return Err(AppError::confirmation_invalid()),
        };
        if !tx.confirmation_tokens().mark_used(&hash, now).await? {
            return Err(AppError::confirmation_invalid());
        }
        Ok(cost)
    }
}

/// The `confirmations.purge` singleton: deletes tokens a day past their expiry, in batches.
pub struct ConfirmationPurge {
    uow: Arc<dyn UnitOfWork>,
    clock: Arc<dyn Clock>,
}

impl fmt::Debug for ConfirmationPurge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfirmationPurge").finish_non_exhaustive()
    }
}

impl ConfirmationPurge {
    pub const NAME: &'static str = "confirmations.purge";
    /// Tokens deleted per transaction.
    pub const BATCH: u32 = 1000;

    pub fn new(uow: Arc<dyn UnitOfWork>, clock: Arc<dyn Clock>) -> Self {
        Self { uow, clock }
    }

    /// One batch; returns how many tokens it deleted.
    pub async fn purge_batch(&self) -> Result<u64, AppError> {
        let keep = time::Duration::try_from(PURGE_AFTER).map_err(AppError::internal)?;
        let before = self.clock.now() - keep;
        let mut tx = self.uow.begin().await?;
        let purged = tx
            .confirmation_tokens()
            .purge_expired(before, Self::BATCH)
            .await?;
        tx.commit().await?;
        Ok(purged)
    }
}

#[async_trait]
impl SingletonTask for ConfirmationPurge {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn interval(&self) -> Duration {
        Duration::from_hours(1)
    }

    async fn tick(&self, guard: &mut dyn SingletonGuard) -> Result<(), AppError> {
        while self.purge_batch().await? == u64::from(Self::BATCH) {
            if !guard.still_held().await {
                break;
            }
        }
        Ok(())
    }
}

/// SHA-256 of the canonical JSON of `params`: equal parameters hash equally whatever their
/// key order.
pub fn params_hash(params: &serde_json::Value) -> Result<[u8; 32], AppError> {
    let canonical = serde_json_canonicalizer::to_vec(params).map_err(AppError::internal)?;
    Ok(Sha256::digest(canonical).into())
}

fn hash(secret: &[u8]) -> TokenHash {
    TokenHash(Sha256::digest(secret).into())
}

/// The stored hash of a presented token; `None` when it is not 32 bytes of base64url.
fn decode(token: &str) -> Option<TokenHash> {
    let secret = URL_SAFE_NO_PAD.decode(token).ok()?;
    (secret.len() == TOKEN_BYTES).then(|| hash(&secret))
}

#[cfg(test)]
mod tests;
