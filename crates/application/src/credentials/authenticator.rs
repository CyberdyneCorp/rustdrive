//! The production [`CredentialAuthenticator`] (tasks 1.5 and 1.6; decisions C2, C4 and C5 of
//! D-4a.6).
//!
//! - A credential is looked up by key ID through the [`CredentialStore`](crate::ports::CredentialStore),
//!   unless this node's [`CredentialCache`] holds it. An S3 secret is opened with the tenant KEK
//!   once per cache period; an app password is checked with Argon2id once per cache period and
//!   password. Expiry is checked on every request, cached or not.
//! - The principal's roles come from the [`RoleDirectory`] (Pyloros, cached 60 s). A user
//!   without any role in the credential's tenant is refused; an unreachable directory is 503.
//! - Failed authentications count in the shared [`RateLimiter`] under
//!   `credential.auth_failed`, once per key ID and once per client address (IPv4, or the IPv6
//!   /64; no per-address limit when the interface knows no address). Past
//!   `access_keys.failed_auth_per_window` either one answers 429 for the rest of the window,
//!   right credentials included. An app-password attempt takes its permits before Argon2id
//!   runs, so concurrent guesses count when they arrive, and gives them back when the password
//!   is right. For S3 the secret is handed to s3s before the signature is known, so unknown
//!   keys are counted by [`CredentialAuthenticator::s3_secret`] and wrong signatures by
//!   [`CredentialAuthenticator::s3_signature_failed`].
//! - `last_used_at` is written at most once a minute per key and node, and the store's
//!   conditional `UPDATE` keeps it to once a minute across nodes. A failed write does not fail
//!   the request.
//! - A key ID names no tenant: the tenant router finds its shard through the catalog's routing
//!   keys (phase 8, T7), and that shard re-checks the key. A key the catalog does not know (an
//!   unknown or revoked one) is refused like a key the shard does not know, and counted the
//!   same way.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_domain::shard::{RoutingKeyKind, ShardId};
use rustdrive_domain::{Credential, CredentialSecret, KeyId, Rate};

use super::cache::{CredentialCache, Slot, Verified};
use super::revocation::RevocationFollower;
use super::{Principal, secrets};
use crate::content::ContentKeys;
use crate::error::{AppError, ErrorCode};
use crate::ports::{
    Clock, CredentialAuthenticator, Presented, RateKey, RateLimiter, RoleDirectory, StoredSecret,
};
use crate::tenancy::{TenantRouter, TenantServices};
use crate::usecases::Services;
use crate::usecases::links::{PasswordChecks, rate_client};

/// The rate-limit action of failed authentications.
pub const AUTH_FAILED: &str = "credential.auth_failed";
/// How often one node writes a key's `last_used_at` (decision C5).
pub const TOUCH_EVERY: Duration = Duration::from_mins(1);
/// The longest presented key ID kept in a rate-limit key.
const MAX_KEY_CHARS: usize = 32;

/// The `access_keys` configuration section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CredentialSettings {
    /// How long a node keeps a looked-up credential.
    pub cache_ttl: Duration,
    /// Failed authentications allowed per key ID and per client address in one window.
    pub failed_auth: Rate,
}

impl Default for CredentialSettings {
    fn default() -> Self {
        Self {
            cache_ttl: Duration::from_secs(30),
            failed_auth: Rate {
                burst: 10,
                per: Duration::from_mins(5),
            },
        }
    }
}

/// Verifies access keys and app passwords. One per s3 or dav role, each with its own caches and
/// revocation followers, one per shard (a node running both roles has two sets, all evicting on
/// revocation).
pub struct CredentialVerifier {
    /// Finds the shard of a key ID, and of a credential's tenant.
    router: Arc<TenantRouter>,
    keys: ContentKeys,
    roles: Arc<dyn RoleDirectory>,
    limiter: Arc<dyn RateLimiter>,
    clock: Arc<dyn Clock>,
    checks: PasswordChecks,
    cache: Arc<CredentialCache>,
    failed_auth: Rate,
}

impl fmt::Debug for CredentialVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialVerifier")
            .field("cache", &self.cache)
            .field("failed_auth", &self.failed_auth)
            .finish_non_exhaustive()
    }
}

impl CredentialVerifier {
    /// Over the database, keys, rate limiter, clock and Argon2id gate of `services`; `roles` is
    /// asked for every principal (wrap it in a `CachedRoleDirectory`). Credentials are looked
    /// up in `services`' database until [`Self::routed`] hands over a router.
    pub fn new(
        services: &Services,
        roles: Arc<dyn RoleDirectory>,
        settings: CredentialSettings,
    ) -> Self {
        Self {
            router: Arc::new(TenantRouter::single(services.clone())),
            keys: services.keys.clone(),
            roles,
            limiter: services.rate_limiter.clone(),
            clock: services.clock.clone(),
            checks: services.settings.links.password_checks.clone(),
            cache: Arc::new(CredentialCache::new(settings.cache_ttl)),
            failed_auth: settings.failed_auth,
        }
    }

    /// Looks credentials up on the shard `router` routes each key ID to (T7).
    #[must_use]
    pub fn routed(mut self, router: Arc<TenantRouter>) -> Self {
        self.router = router;
        self
    }

    /// What evicts this node's cache when a credential of a tenant on `shard` is revoked: run
    /// it on that shard's event bus. A revocation is an event of the key's shard, so the cache
    /// needs one follower per shard the router serves (`None` for a shard it does not).
    pub fn revocation_follower(&self, shard: &ShardId) -> Option<RevocationFollower> {
        let events = self.router.shard(shard)?.shard_wide().uow.clone();
        Some(RevocationFollower::new(self.cache.clone(), events))
    }

    /// The services of the shard holding `key`; a key the catalog does not know is refused.
    async fn shard_of(&self, key: &KeyId) -> Result<TenantServices, AppError> {
        let routed = self.router.route(RoutingKeyKind::AccessKey, key.as_str());
        routed.await?.ok_or_else(refused)
    }

    /// The rate-limit keys of a presented credential: its key ID, and its client address when
    /// known.
    fn limits(presented: &Presented) -> Vec<RateKey> {
        let key: String = presented.key_id.chars().take(MAX_KEY_CHARS).collect();
        let mut limits = vec![RateKey::new(AUTH_FAILED, format!("key {key}"))];
        if let Some(ip) = presented.client_ip {
            limits.push(RateKey::new(AUTH_FAILED, format!("ip {}", rate_client(ip))));
        }
        limits
    }

    /// 429 when the key ID or the client address is past its limit; takes nothing.
    async fn require_unblocked(&self, presented: &Presented) -> Result<(), AppError> {
        for key in Self::limits(presented) {
            self.limiter
                .require_unblocked(&key, self.failed_auth)
                .await?;
        }
        Ok(())
    }

    /// Counts one failure against every limit of `presented`.
    async fn count_failure(&self, presented: &Presented) -> Result<(), AppError> {
        for key in Self::limits(presented) {
            // Past the limit already: the next attempt is refused by `require_unblocked`.
            let _limited = self.limiter.acquire(&key, self.failed_auth).await?;
        }
        Ok(())
    }

    /// Takes a permit from every limit, or none: 429 when one is exhausted.
    async fn reserve(&self, limits: &[RateKey]) -> Result<(), AppError> {
        for (taken, key) in limits.iter().enumerate() {
            if let Err(limited) = self.limiter.require(key, self.failed_auth).await {
                self.release(&limits[..taken]).await?;
                return Err(limited);
            }
        }
        Ok(())
    }

    async fn release(&self, limits: &[RateKey]) -> Result<(), AppError> {
        for key in limits {
            self.limiter.release(key, self.failed_auth).await?;
        }
        Ok(())
    }

    /// `result`, counting it as a failed authentication when it is one.
    async fn counted<T>(
        &self,
        presented: &Presented,
        result: Result<T, AppError>,
    ) -> Result<T, AppError> {
        if let Err(err) = &result
            && err.is(ErrorCode::Unauthenticated)
        {
            self.count_failure(presented).await?;
        }
        result
    }

    /// The active S3 key `presented` names, with its opened secret.
    async fn s3_key(&self, presented: &Presented) -> Result<Verified, AppError> {
        let key = parse(presented)?;
        let slot = Slot::S3(key.clone());
        if let Some(found) = self.cache.get(&slot) {
            return self.active(found);
        }
        let generation = self.cache.generation();
        let shard = self.shard_of(&key).await?;
        let mut tx = shard.uow.begin().await?;
        let stored = tx
            .credentials()
            .find_active(&key, self.clock.now())
            .await?
            .filter(|s| routed_to(&shard, &s.credential))
            .ok_or_else(refused)?;
        let StoredSecret::Sealed {
            ciphertext,
            kek_version,
        } = &stored.secret
        else {
            return Err(refused());
        };
        let tenant = stored.credential.tenant;
        let secret = secrets::open(
            &self.keys,
            tx.tenants(),
            (tenant, &key),
            ciphertext,
            *kek_version,
        )
        .await?;
        tx.rollback().await?;
        let found = Verified {
            credential: stored.credential,
            secret: Some(secret),
        };
        self.cache.put(generation, slot, found.clone());
        Ok(found)
    }

    /// The active app password `presented` names, if `password` is its password. Permits are
    /// taken before Argon2id runs and given back unless the password was wrong.
    async fn app_password(
        &self,
        presented: &Presented,
        password: &CredentialSecret,
    ) -> Result<Verified, AppError> {
        let key = parse(presented);
        let key = self.counted(presented, key).await?;
        let slot = Slot::Basic(key.clone(), secrets::password_digest(password));
        if let Some(found) = self.cache.get(&slot) {
            let found = self.active(found);
            return self.counted(presented, found).await;
        }
        let generation = self.cache.generation();
        let limits = Self::limits(presented);
        self.reserve(&limits).await?;
        let checked = self.check_password(&key, password).await;
        if !matches!(&checked, Err(e) if e.is(ErrorCode::Unauthenticated)) {
            self.release(&limits).await?;
        }
        let found = checked?;
        self.cache.put(generation, slot, found.clone());
        Ok(found)
    }

    async fn check_password(
        &self,
        key: &KeyId,
        password: &CredentialSecret,
    ) -> Result<Verified, AppError> {
        let shard = self.shard_of(key).await?;
        let mut tx = shard.uow.begin().await?;
        let stored = tx.credentials().find_active(key, self.clock.now()).await?;
        tx.rollback().await?;
        let Some(stored) = stored.filter(|s| routed_to(&shard, &s.credential)) else {
            return Err(refused());
        };
        let StoredSecret::PasswordHash(phc) = stored.secret else {
            return Err(refused());
        };
        let matched = self
            .checks
            .verify(password.expose().to_owned(), phc)
            .await?;
        if !matched {
            return Err(refused());
        }
        Ok(Verified {
            credential: stored.credential,
            secret: None,
        })
    }

    /// `found` unless it expired since it was cached.
    fn active(&self, found: Verified) -> Result<Verified, AppError> {
        if found.credential.is_expired(self.clock.now()) {
            return Err(refused());
        }
        Ok(found)
    }

    /// The principal of `credential`: its user's roles in its tenant, none being a refusal.
    async fn principal(&self, credential: &Credential) -> Result<Principal, AppError> {
        let grant = self
            .roles
            .roles_of(credential.tenant, &credential.subject)
            .await?;
        if grant.roles.is_empty() {
            return Err(refused());
        }
        self.touch(credential).await;
        Ok(Principal::new(credential, grant))
    }

    /// Records the use, at most once a minute; a failure only loses this update.
    async fn touch(&self, credential: &Credential) {
        let key = &credential.key_id;
        if !self.cache.due_for_touch(key, TOUCH_EVERY) {
            return;
        }
        let Ok(shard) = self.router.services(credential.tenant).await else {
            return;
        };
        let Ok(mut tx) = shard.uow.begin().await else {
            return;
        };
        if tx.credentials().touch(key, self.clock.now()).await.is_ok() {
            let _committed = tx.commit().await;
        }
    }
}

/// The shard re-checks a routed key: it must belong to the tenant the catalog named.
fn routed_to(shard: &TenantServices, credential: &Credential) -> bool {
    shard.tenant().is_none_or(|t| t == credential.tenant)
}

fn parse(presented: &Presented) -> Result<KeyId, AppError> {
    KeyId::parse(presented.key_id.as_str()).map_err(|_| refused())
}

fn refused() -> AppError {
    AppError::new(ErrorCode::Unauthenticated, "the credential is not valid")
}

#[async_trait]
impl CredentialAuthenticator for CredentialVerifier {
    async fn s3_secret(&self, presented: &Presented) -> Result<CredentialSecret, AppError> {
        self.require_unblocked(presented).await?;
        let found = self.s3_key(presented).await;
        let found = self.counted(presented, found).await?;
        found.secret.ok_or_else(refused)
    }

    async fn s3_signature_failed(&self, presented: &Presented) -> Result<(), AppError> {
        self.count_failure(presented).await
    }

    async fn s3_principal(&self, presented: &Presented) -> Result<Principal, AppError> {
        let found = self.s3_key(presented).await?;
        self.principal(&found.credential).await
    }

    async fn basic(
        &self,
        presented: &Presented,
        password: &CredentialSecret,
    ) -> Result<Principal, AppError> {
        self.require_unblocked(presented).await?;
        let found = self.app_password(presented, password).await?;
        self.principal(&found.credential).await
    }
}

#[cfg(test)]
#[path = "authenticator_tests.rs"]
mod tests;
