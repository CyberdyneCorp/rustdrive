//! The issuer's signing keys (JWKS), cached.
//!
//! A cached key is always served at once, even when the cache is older than its TTL: an
//! expired cache is refreshed in the background, so a slow or black-holed issuer never delays
//! requests whose key is known. Only a request naming a key ID the cache does not hold (key
//! rotation at the issuer) waits for a fetch.
//!
//! Fetches run one at a time and at most once per minimum refresh interval (default
//! [`JwksCache::MIN_REFRESH_INTERVAL`]), so forged key IDs cannot make every request hit the
//! issuer. When a refresh fails, keys already cached keep working.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use jsonwebtoken::jwk::{Jwk, JwkSet, PublicKeyUse};
use jsonwebtoken::{Algorithm, AlgorithmFamily, DecodingKey};
use tokio::time::Instant;

use crate::discovery::CachedDiscovery;

/// A verification key and the algorithm it is bound to, if the JWK names one.
#[derive(Clone)]
pub struct VerifyKey {
    pub key: DecodingKey,
    pub alg: Option<Algorithm>,
}

impl std::fmt::Debug for VerifyKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VerifyKey")
            .field("family", &self.key.family())
            .field("alg", &self.alg)
            .finish()
    }
}

impl VerifyKey {
    /// Whether a token header's `alg` may be verified with this key: an asymmetric algorithm
    /// of the key's family, and the JWK's own `alg` when it names one.
    pub fn accepts(&self, alg: Algorithm) -> bool {
        alg.family() != AlgorithmFamily::Hmac
            && alg.family() == self.key.family()
            && self.alg.is_none_or(|bound| bound == alg)
    }
}

/// The key set could not be fetched.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the issuer's signing keys are unavailable: {0}")]
pub struct JwksUnavailable(pub String);

/// The outcome of looking up a key ID.
#[derive(Debug)]
pub enum KeyLookup {
    Found(VerifyKey),
    /// The issuer does not publish the key: a fetch started after the lookup began and the
    /// key was not in it.
    Unknown,
    /// The key is not cached and the set was fetched too recently to fetch it again. The key
    /// may be new at the issuer, so the caller should retry after this long.
    RetryAfter(Duration),
}

#[derive(Debug, Default)]
struct State {
    keys: HashMap<String, VerifyKey>,
    /// When the fetch that produced the cached keys started.
    fetched_at: Option<Instant>,
    /// When a fetch was last started, successful or not.
    attempted_at: Option<Instant>,
    /// Why the last attempt failed; cleared by a successful fetch.
    last_error: Option<JwksUnavailable>,
}

impl State {
    fn is_fresh(&self, ttl: Duration) -> bool {
        self.fetched_at.is_some_and(|t| t.elapsed() < ttl)
    }

    /// Records the start of a fetch if the throttle allows one.
    fn claim_fetch(&mut self, min_interval: Duration) -> bool {
        let allowed = self
            .attempted_at
            .is_none_or(|t| t.elapsed() >= min_interval);
        if allowed {
            self.attempted_at = Some(Instant::now());
        }
        allowed
    }

    fn lookup(
        &self,
        kid: &str,
        asked_at: Instant,
        min_interval: Duration,
    ) -> Result<KeyLookup, JwksUnavailable> {
        if let Some(key) = self.keys.get(kid) {
            return Ok(KeyLookup::Found(key.clone()));
        }
        if let Some(err) = &self.last_error {
            return Err(err.clone());
        }
        if self.fetched_at.is_some_and(|t| t >= asked_at) {
            return Ok(KeyLookup::Unknown);
        }
        let since = self.attempted_at.map_or(min_interval, |t| t.elapsed());
        Ok(KeyLookup::RetryAfter(min_interval.saturating_sub(since)))
    }
}

/// What a fetch needs; shared with background refresh tasks.
#[derive(Debug)]
struct Shared {
    http: reqwest::Client,
    discovery: Arc<CachedDiscovery>,
    state: Mutex<State>,
    /// Held for the whole of a fetch: one fetch at a time, and a request waiting for an
    /// uncached key sees the result of the fetch in flight.
    flight: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Debug)]
pub struct JwksCache {
    shared: Arc<Shared>,
    ttl: Duration,
    min_refresh_interval: Duration,
}

impl JwksCache {
    /// Default minimum time between two fetches.
    pub const MIN_REFRESH_INTERVAL: Duration = Duration::from_secs(10);

    pub fn new(http: reqwest::Client, discovery: Arc<CachedDiscovery>, ttl: Duration) -> Self {
        Self {
            shared: Arc::new(Shared {
                http,
                discovery,
                state: Mutex::default(),
                flight: Arc::default(),
            }),
            ttl,
            min_refresh_interval: Self::MIN_REFRESH_INTERVAL,
        }
    }

    /// Changes the minimum time between two fetches (tests use zero).
    #[must_use]
    pub fn with_min_refresh_interval(mut self, interval: Duration) -> Self {
        self.min_refresh_interval = interval;
        self
    }

    /// The key with ID `kid`, or why there is none: see [`KeyLookup`]. An error means the key
    /// is not cached and the last fetch failed.
    pub async fn key(&self, kid: &str) -> Result<KeyLookup, JwksUnavailable> {
        let asked_at = Instant::now();
        if let Some(key) = self.cached(kid) {
            return Ok(KeyLookup::Found(key));
        }
        let _flight = self.shared.flight.lock().await;
        let fetch = {
            let mut state = self.shared.lock();
            !state.keys.contains_key(kid) && state.claim_fetch(self.min_refresh_interval)
        };
        if fetch {
            self.shared.refresh().await;
        }
        self.shared
            .lock()
            .lookup(kid, asked_at, self.min_refresh_interval)
    }

    /// The cached key, if any. When the cache has expired, a background refresh starts
    /// (unless one is running or the throttle forbids it) and the cached key is served anyway.
    fn cached(&self, kid: &str) -> Option<VerifyKey> {
        let mut state = self.shared.lock();
        let key = state.keys.get(kid).cloned()?;
        if !state.is_fresh(self.ttl) {
            self.refresh_in_background(&mut state);
        }
        Some(key)
    }

    fn refresh_in_background(&self, state: &mut State) {
        let Ok(flight) = self.shared.flight.clone().try_lock_owned() else {
            return; // a fetch is already running
        };
        if state.claim_fetch(self.min_refresh_interval) {
            let shared = self.shared.clone();
            tokio::spawn(async move {
                shared.refresh().await;
                drop(flight);
            });
        }
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        // Each critical section leaves the state consistent, so a poisoned lock is usable.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Refetches the key set; the caller has claimed the fetch and holds the flight lock. On
    /// failure the cached keys stay, so known keys keep working, and the discovery document
    /// is refetched next time in case the JWKS moved.
    async fn refresh(&self) {
        let result = self.fetch().await;
        if let Err(err) = &result {
            tracing::warn!(error = %err, "JWKS refresh failed");
            self.discovery.invalidate().await;
        }
        let mut state = self.lock();
        match result {
            Ok(keys) => {
                state.keys = keys;
                state.fetched_at = state.attempted_at;
                state.last_error = None;
            }
            Err(err) => state.last_error = Some(err),
        }
    }

    async fn fetch(&self) -> Result<HashMap<String, VerifyKey>, JwksUnavailable> {
        let unavailable = |e: &dyn std::fmt::Display| JwksUnavailable(e.to_string());
        let doc = self.discovery.get().await.map_err(|e| unavailable(&e))?;
        let uri = doc
            .jwks_uri
            .as_deref()
            .ok_or_else(|| JwksUnavailable("discovery names no jwks_uri".into()))?;
        let response = self
            .http
            .get(uri)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| unavailable(&e.without_url()))?;
        let set: JwkSet = response.json().await.map_err(|e| unavailable(&e))?;
        Ok(verify_keys(&set))
    }
}

/// The signature keys of a set, by key ID. Keys without an ID, encryption keys, symmetric
/// keys and keys this build cannot use are skipped.
fn verify_keys(set: &JwkSet) -> HashMap<String, VerifyKey> {
    set.keys
        .iter()
        .filter_map(|jwk| Some((jwk.common.key_id.clone()?, verify_key(jwk)?)))
        .collect()
}

fn verify_key(jwk: &Jwk) -> Option<VerifyKey> {
    if matches!(jwk.common.public_key_use, Some(PublicKeyUse::Encryption)) {
        return None;
    }
    let key = DecodingKey::from_jwk(jwk).ok()?;
    if key.family() == AlgorithmFamily::Hmac {
        return None;
    }
    let alg = match jwk.common.key_algorithm {
        Some(alg) => Some(Algorithm::try_from(alg).ok()?),
        None => None,
    };
    Some(VerifyKey { key, alg })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn set(keys: &serde_json::Value) -> JwkSet {
        serde_json::from_value(json!({ "keys": keys })).unwrap()
    }

    const N: &str = "ttpe-fOJU34qPgg4Uhg0U5ciprDM7D29gHjCOn3Ui3dQP5CccsJRbfEIL0J-STDWeI1CzgUa6mIGeWTRFSkkkhS8BRBiHb89cJYJXvD9Jc3hvBcGuLTfif7YOhqoV1J-NF5r0_hDbTrYlECi30rmL_oUGGXWpxAcCPgQXJRcVw1maCUNSLJg5Ofmd38v6qXFw5ldixGxOA0AltUX0-fHMjfoNUYby_TzdVX9j43Uw3cZNgWMRQSXhEPKrXBdp6_u4YQ0tFmu28_eK2ckWeTHLSh2XEalN0QGuWz5x_6TU4iv0wYDGTWwO0qzo-alwqzMSJpQ0GmG5SiiYCx5c9fnHQ";

    #[test]
    fn only_usable_signature_keys_with_an_id_are_kept() {
        let keys = verify_keys(&set(&json!([
            {"kty": "RSA", "kid": "sig", "alg": "RS256", "use": "sig", "n": N, "e": "AQAB"},
            {"kty": "RSA", "kid": "any", "n": N, "e": "AQAB"},
            {"kty": "RSA", "kid": "enc", "use": "enc", "n": N, "e": "AQAB"},
            {"kty": "RSA", "n": N, "e": "AQAB"},
            {"kty": "oct", "kid": "hmac", "k": "c2VjcmV0"},
        ])));
        let mut ids: Vec<_> = keys.keys().map(String::as_str).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["any", "sig"]);
        assert_eq!(keys["sig"].alg, Some(Algorithm::RS256));
        assert_eq!(keys["any"].alg, None);
    }

    #[test]
    fn a_key_accepts_only_asymmetric_algorithms_of_its_family_and_binding() {
        let keys = verify_keys(&set(&json!([
            {"kty": "RSA", "kid": "bound", "alg": "RS256", "n": N, "e": "AQAB"},
            {"kty": "RSA", "kid": "free", "n": N, "e": "AQAB"},
        ])));
        assert!(keys["bound"].accepts(Algorithm::RS256));
        assert!(!keys["bound"].accepts(Algorithm::RS512));
        assert!(keys["free"].accepts(Algorithm::PS256));
        assert!(!keys["free"].accepts(Algorithm::HS256));
        assert!(!keys["free"].accepts(Algorithm::ES256));
    }
}
