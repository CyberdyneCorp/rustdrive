//! The issuer's `OpenID` discovery document: the readiness probe, and the JWKS and
//! introspection endpoints the verifier uses.

use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::{HealthProbe, ProbeError};
use serde::Deserialize;
use tokio::sync::OnceCell;

/// The parts of the discovery document Rustdrive reads.
#[derive(Debug, Clone, Deserialize)]
pub struct Discovery {
    pub issuer: String,
    #[serde(default)]
    pub jwks_uri: Option<String>,
    #[serde(default)]
    pub introspection_endpoint: Option<String>,
}

/// Why the discovery document could not be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DiscoveryError {
    #[error("discovery request failed: {0}")]
    Request(String),
    #[error("discovery returned {0}")]
    Status(u16),
    #[error("discovery document is not valid JSON")]
    Json,
    #[error("discovery document names a different issuer")]
    IssuerMismatch,
}

/// Fetches discovery documents of one issuer.
#[derive(Debug, Clone)]
pub struct DiscoveryClient {
    issuer: String,
    http: reqwest::Client,
}

impl DiscoveryClient {
    pub fn new(issuer: &str, http: reqwest::Client) -> Self {
        Self {
            issuer: normalize(issuer),
            http,
        }
    }

    pub fn issuer(&self) -> &str {
        &self.issuer
    }

    fn url(&self) -> String {
        format!("{}/.well-known/openid-configuration", self.issuer)
    }

    /// Fetches the document and checks that it names the configured issuer.
    pub async fn fetch(&self) -> Result<Discovery, DiscoveryError> {
        let response = self
            .http
            .get(self.url())
            .send()
            .await
            .map_err(|e| DiscoveryError::Request(e.without_url().to_string()))?;
        if !response.status().is_success() {
            return Err(DiscoveryError::Status(response.status().as_u16()));
        }
        let doc: Discovery = response.json().await.map_err(|_| DiscoveryError::Json)?;
        if normalize(&doc.issuer) != self.issuer {
            return Err(DiscoveryError::IssuerMismatch);
        }
        Ok(doc)
    }
}

/// The discovery document, fetched on first use and then kept. A failed fetch is retried on
/// the next call.
#[derive(Debug)]
pub struct CachedDiscovery {
    client: DiscoveryClient,
    doc: OnceCell<Discovery>,
}

impl CachedDiscovery {
    pub fn new(client: DiscoveryClient) -> Self {
        Self {
            client,
            doc: OnceCell::new(),
        }
    }

    pub async fn get(&self) -> Result<&Discovery, DiscoveryError> {
        self.doc.get_or_try_init(|| self.client.fetch()).await
    }
}

fn normalize(issuer: &str) -> String {
    issuer.trim_end_matches('/').to_owned()
}

/// Checks that the issuer publishes a discovery document naming itself as issuer.
#[derive(Debug, Clone)]
pub struct DiscoveryProbe {
    client: DiscoveryClient,
}

impl DiscoveryProbe {
    pub fn new(issuer: &str) -> Result<Self, reqwest::Error> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(3))
            .build()?;
        Ok(Self {
            client: DiscoveryClient::new(issuer, http),
        })
    }
}

#[async_trait]
impl HealthProbe for DiscoveryProbe {
    fn name(&self) -> &'static str {
        "identity_provider"
    }

    async fn check(&self) -> Result<(), ProbeError> {
        self.client
            .fetch()
            .await
            .map(drop)
            .map_err(|e| ProbeError(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, routing::get};
    use std::collections::HashMap;

    /// Serves a discovery document; `issuer_in_doc` overrides the issuer it names.
    async fn serve(issuer_in_doc: Option<&str>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let doc: HashMap<&str, String> = [
            ("issuer", issuer_in_doc.unwrap_or(&base).to_owned()),
            ("jwks_uri", format!("{base}/jwks")),
        ]
        .into();
        let app = Router::new().route(
            "/.well-known/openid-configuration",
            get(move || async move { Json(doc) }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        base
    }

    #[tokio::test]
    async fn ready_when_discovery_names_the_issuer() {
        let base = serve(None).await;
        DiscoveryProbe::new(&base).unwrap().check().await.unwrap();
    }

    #[tokio::test]
    async fn not_ready_when_issuer_differs() {
        let base = serve(Some("https://elsewhere.example")).await;
        assert!(DiscoveryProbe::new(&base).unwrap().check().await.is_err());
    }

    #[tokio::test]
    async fn not_ready_when_unreachable() {
        let probe = DiscoveryProbe::new("http://127.0.0.1:1").unwrap();
        assert!(probe.check().await.is_err());
    }

    #[tokio::test]
    async fn the_cached_document_carries_the_endpoints() {
        let base = serve(Some("")).await;
        // An issuer with a trailing slash matches the document's issuer without one.
        let cached = CachedDiscovery::new(DiscoveryClient::new(
            &format!("{base}/"),
            reqwest::Client::new(),
        ));
        let err = cached.get().await.unwrap_err();
        assert_eq!(err, DiscoveryError::IssuerMismatch);

        let base = serve(None).await;
        let cached = CachedDiscovery::new(DiscoveryClient::new(
            &format!("{base}/"),
            reqwest::Client::new(),
        ));
        let doc = cached.get().await.unwrap();
        assert_eq!(
            doc.jwks_uri.as_deref(),
            Some(format!("{base}/jwks").as_str())
        );
        assert_eq!(doc.introspection_endpoint, None);
    }
}
