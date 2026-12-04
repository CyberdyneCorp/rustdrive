//! Token introspection (RFC 7662): the fallback when a token cannot be verified locally,
//! because it is not a JWT or the issuer's signing keys cannot be fetched.

use std::sync::Arc;

use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::{Map, Value};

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
}

impl IntrospectionClient {
    pub fn new(
        http: reqwest::Client,
        discovery: Arc<CachedDiscovery>,
        credentials: IntrospectionCredentials,
    ) -> Self {
        Self {
            http,
            discovery,
            credentials,
        }
    }

    /// The token's claims when the issuer reports it active, `None` when it is not.
    pub async fn introspect(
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
