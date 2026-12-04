//! [`PylorosAuth`]: the [`AuthPort`] that verifies Pyloros access tokens.
//!
//! A JWT is verified locally against the issuer's JWKS: signature, `iss`, `aud`, `exp` and
//! `nbf` (with the configured clock skew). When local verification is not possible, because
//! the token is not a JWT or the key set cannot be fetched, the token is introspected instead,
//! if introspection credentials are configured.
//!
//! Every rejection is the same `unauthenticated` error, so a caller learns nothing about why;
//! the reason is logged at debug level. An unreachable issuer is `unavailable` (503) with
//! `Retry-After`, and so is a key ID that is not cached while the JWKS refresh throttle is
//! closed: the key may have just been rotated in, so the client should retry, not log in again.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use jsonwebtoken::{Algorithm, Header, Validation, decode, decode_header};
use rustdrive_application::ports::AuthPort;
use rustdrive_application::ports::auth::Identity;
use rustdrive_application::{AppError, ErrorCode};
use serde_json::{Map, Value};

use crate::claims::{ClaimMapper, Claims};
use crate::discovery::{CachedDiscovery, DiscoveryClient};
use crate::introspect::{IntrospectionClient, IntrospectionCredentials};
use crate::jwks::{JwksCache, KeyLookup, VerifyKey};

/// How long callers should wait before retrying when the issuer is unreachable.
const ISSUER_RETRY: Duration = Duration::from_secs(5);

/// What the verifier needs from the `identity` configuration section.
#[derive(Debug, Clone)]
pub struct PylorosConfig {
    pub issuer: String,
    pub audience: String,
    /// The Pyloros client whose roles are Rustdrive's.
    pub roles_client_id: String,
    pub jwks_cache: Duration,
    pub clock_skew: Duration,
    pub introspection: Option<IntrospectionCredentials>,
    /// Timeout of each request to the issuer.
    pub http_timeout: Duration,
}

impl PylorosConfig {
    pub fn new(issuer: &str, audience: &str, roles_client_id: &str) -> Self {
        Self {
            issuer: issuer.to_owned(),
            audience: audience.to_owned(),
            roles_client_id: roles_client_id.to_owned(),
            jwks_cache: Duration::from_secs(300),
            clock_skew: Duration::from_secs(30),
            introspection: None,
            http_timeout: Duration::from_secs(5),
        }
    }
}

#[derive(Debug)]
pub struct PylorosAuth {
    issuer: String,
    audience: String,
    leeway: u64,
    jwks: JwksCache,
    introspection: Option<IntrospectionClient>,
    mapper: ClaimMapper,
}

impl PylorosAuth {
    pub fn new(config: PylorosConfig) -> Result<Self, reqwest::Error> {
        let http = reqwest::Client::builder()
            .timeout(config.http_timeout)
            .build()?;
        let discovery = Arc::new(CachedDiscovery::new(DiscoveryClient::new(
            &config.issuer,
            http.clone(),
        )));
        let introspection = config
            .introspection
            .map(|c| IntrospectionClient::new(http.clone(), discovery.clone(), c));
        Ok(Self {
            issuer: discovery_issuer(&config.issuer),
            audience: config.audience,
            leeway: config.clock_skew.as_secs(),
            jwks: JwksCache::new(http, discovery, config.jwks_cache),
            introspection,
            mapper: ClaimMapper::new(&config.roles_client_id),
        })
    }

    /// Changes the minimum time between two JWKS fetches (see [`JwksCache`]).
    #[must_use]
    pub fn with_min_jwks_refresh_interval(mut self, interval: Duration) -> Self {
        self.jwks = self.jwks.with_min_refresh_interval(interval);
        self
    }

    async fn verify_jwt(&self, token: &str, header: &Header) -> Result<Claims, AppError> {
        let kid = header
            .kid
            .as_deref()
            .ok_or_else(|| rejected("the token names no key ID"))?;
        match self.jwks.key(kid).await {
            Ok(KeyLookup::Found(key)) => self.decode(token, header.alg, &key),
            Ok(KeyLookup::Unknown) => Err(rejected("unknown key ID")),
            Ok(KeyLookup::RetryAfter(wait)) => Err(issuer_unavailable(ceil_secs(wait))),
            Err(err) => {
                tracing::warn!(error = %err, "falling back to token introspection");
                self.introspect(token).await
            }
        }
    }

    fn decode(&self, token: &str, alg: Algorithm, key: &VerifyKey) -> Result<Claims, AppError> {
        if !key.accepts(alg) {
            return Err(rejected("algorithm does not match the key"));
        }
        let mut validation = Validation::new(alg);
        validation.leeway = self.leeway;
        validation.validate_nbf = true;
        validation.set_issuer(&[&self.issuer]);
        validation.set_audience(&[&self.audience]);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        decode::<Claims>(token, &key.key, &validation)
            .map(|data| data.claims)
            .map_err(|e| rejected(&e.to_string()))
    }

    async fn introspect(&self, token: &str) -> Result<Claims, AppError> {
        let Some(client) = &self.introspection else {
            return Err(issuer_unavailable(ISSUER_RETRY));
        };
        match client.introspect(token).await {
            Ok(Some(claims)) => self.introspected(claims),
            Ok(None) => Err(rejected("introspection: inactive")),
            Err(err) => Err(issuer_unavailable(ISSUER_RETRY).with_source(err)),
        }
    }

    /// A token that is not a JWT can only be introspected; without introspection it is
    /// simply invalid.
    async fn introspect_opaque(&self, token: &str) -> Result<Claims, AppError> {
        if self.introspection.is_none() {
            return Err(rejected("not a JWT"));
        }
        self.introspect(token).await
    }

    /// Checks issuer and audience of an active token's introspection response.
    fn introspected(&self, claims: Map<String, Value>) -> Result<Claims, AppError> {
        let issuer_ok = claims
            .get("iss")
            .and_then(Value::as_str)
            .is_none_or(|iss| discovery_issuer(iss) == self.issuer);
        if !issuer_ok || !has_audience(claims.get("aud"), &self.audience) {
            return Err(rejected("introspection: foreign token"));
        }
        serde_json::from_value(Value::Object(claims))
            .map_err(|e| rejected(&format!("introspection: {e}")))
    }
}

#[async_trait]
impl AuthPort for PylorosAuth {
    async fn verify(&self, bearer: &str) -> Result<Identity, AppError> {
        let claims = match decode_header(bearer) {
            Ok(header) => self.verify_jwt(bearer, &header).await?,
            Err(_) => self.introspect_opaque(bearer).await?,
        };
        Ok(self.mapper.identity(claims))
    }
}

/// `aud` is a string or an array of strings (RFC 7519 section 4.1.3).
fn has_audience(aud: Option<&Value>, audience: &str) -> bool {
    match aud {
        Some(Value::String(one)) => one == audience,
        Some(Value::Array(many)) => many.iter().any(|v| v.as_str() == Some(audience)),
        _ => false,
    }
}

fn discovery_issuer(issuer: &str) -> String {
    issuer.trim_end_matches('/').to_owned()
}

/// The issuer cannot be asked right now; the client should retry after `wait`.
fn issuer_unavailable(wait: Duration) -> AppError {
    AppError::unavailable("the identity provider is unreachable; retry later")
        .with_retry_after(wait)
}

/// `wait` rounded up to whole seconds, at least one (the `Retry-After` header counts seconds).
fn ceil_secs(wait: Duration) -> Duration {
    let secs = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
    Duration::from_secs(secs.max(1))
}

fn rejected(reason: &str) -> AppError {
    tracing::debug!(reason, "bearer token rejected");
    AppError::new(ErrorCode::Unauthenticated, "the bearer token is not valid")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn audience_may_be_a_string_or_an_array() {
        assert!(has_audience(Some(&json!("api")), "api"));
        assert!(has_audience(Some(&json!(["x", "api"])), "api"));
        assert!(!has_audience(Some(&json!(["x"])), "api"));
        assert!(!has_audience(None, "api"));
    }

    #[test]
    fn retry_after_is_rounded_up_to_whole_seconds() {
        assert_eq!(ceil_secs(Duration::ZERO), Duration::from_secs(1));
        assert_eq!(
            ceil_secs(Duration::from_millis(1500)),
            Duration::from_secs(2)
        );
        assert_eq!(ceil_secs(Duration::from_secs(3)), Duration::from_secs(3));
    }
}
