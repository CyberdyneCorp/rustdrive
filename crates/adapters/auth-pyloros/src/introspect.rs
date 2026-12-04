//! Token introspection (RFC 7662): the fallback when a token cannot be verified locally,
//! because it is not a JWT or the issuer's signing keys cannot be fetched.
//!
//! After a failed introspection request, further requests are refused without contacting the
//! issuer for [`IntrospectionClient::RETRY_INTERVAL`], so garbage bearer tokens sent during an
//! outage do not each cost an issuer request and a timeout.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::{Map, Value};
use tokio::time::Instant;

use crate::discovery::CachedDiscovery;

/// Client credentials for the introspection endpoint.
#[derive(Debug, Clone)]
pub struct IntrospectionCredentials {
    pub client_id: String,
    pub client_secret: SecretString,
}

/// Introspection could not be performed (as opposed to the token being inactive).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("token introspection is unavailable: {0}")]
pub struct IntrospectionUnavailable(pub String);

#[derive(Deserialize)]
struct Response {
    #[serde(default)]
    active: bool,
    #[serde(flatten)]
    claims: Map<String, Value>,
}

#[derive(Debug)]
pub struct IntrospectionClient {
    http: reqwest::Client,
    discovery: Arc<CachedDiscovery>,
    credentials: IntrospectionCredentials,
    retry_interval: Duration,
    /// When the last request failed; cleared by a successful one.
    failed_at: Mutex<Option<Instant>>,
}

impl IntrospectionClient {
    /// How long introspection stays off after a failed request.
    pub const RETRY_INTERVAL: Duration = Duration::from_secs(5);

    pub fn new(
        http: reqwest::Client,
        discovery: Arc<CachedDiscovery>,
        credentials: IntrospectionCredentials,
    ) -> Self {
        Self {
            http,
            discovery,
            credentials,
            retry_interval: Self::RETRY_INTERVAL,
            failed_at: Mutex::default(),
        }
    }

    /// The token's claims when the issuer reports it active, `None` when it is not.
    pub async fn introspect(
        &self,
        token: &str,
    ) -> Result<Option<Map<String, Value>>, IntrospectionUnavailable> {
        if self.recently_failed() {
            return Err(IntrospectionUnavailable("a recent request failed".into()));
        }
        let result = self.request(token).await;
        let failed = result.is_err();
        *self
            .failed_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = failed.then(Instant::now);
        if failed {
            self.discovery.invalidate().await;
        }
        result
    }

    fn recently_failed(&self) -> bool {
        self.failed_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some_and(|at| at.elapsed() < self.retry_interval)
    }

    async fn request(
        &self,
        token: &str,
    ) -> Result<Option<Map<String, Value>>, IntrospectionUnavailable> {
        let unavailable = |e: &dyn std::fmt::Display| IntrospectionUnavailable(e.to_string());
        let doc = self.discovery.get().await.map_err(|e| unavailable(&e))?;
        let endpoint = doc
            .introspection_endpoint
            .as_deref()
            .ok_or_else(|| IntrospectionUnavailable("discovery names no endpoint".into()))?;
        let response = self
            .http
            .post(endpoint)
            .basic_auth(
                &self.credentials.client_id,
                Some(self.credentials.client_secret.expose_secret()),
            )
            .form(&[("token", token), ("token_type_hint", "access_token")])
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| unavailable(&e.without_url()))?;
        let body: Response = response.json().await.map_err(|e| unavailable(&e))?;
        Ok(body.active.then_some(body.claims))
    }
}
