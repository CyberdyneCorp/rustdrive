//! The issuer's `OpenID` discovery document: the readiness probe, and the JWKS and
//! introspection endpoints the verifier uses.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::{HealthProbe, ProbeError};
use serde::Deserialize;
use tokio::sync::Mutex;
use tokio::time::Instant;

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

/// The discovery document, fetched on first use and then kept.
///
/// A failed fetch is remembered for [`CachedDiscovery::RETRY_INTERVAL`]: until then callers get
/// the same error (or the previous document, if there is one) without a request to the issuer,
/// so an outage does not turn every request into a discovery fetch. When a JWKS or
/// introspection request fails, the caller [`invalidate`](CachedDiscovery::invalidate)s the
/// document, and the next call refetches it, which picks up moved endpoints.
#[derive(Debug)]
pub struct CachedDiscovery {
    client: DiscoveryClient,
    retry_interval: Duration,
    /// Held during a fetch, so concurrent callers share one request.
    state: Mutex<DiscoveryState>,
}

#[derive(Debug, Default)]
struct DiscoveryState {
    doc: Option<Arc<Discovery>>,
    /// The document should be refetched before it is used again.
    stale: bool,
    /// When the last fetch failed, and why.
    failure: Option<(Instant, DiscoveryError)>,
}

impl DiscoveryState {
    fn recent_failure(&self, interval: Duration) -> Option<DiscoveryError> {
        self.failure
            .as_ref()
            .filter(|(at, _)| at.elapsed() < interval)
            .map(|(_, err)| err.clone())
    }

    /// The previous document when there is one, the error otherwise.
    fn fallback(&self, err: DiscoveryError) -> Result<Arc<Discovery>, DiscoveryError> {
        self.doc.clone().ok_or(err)
    }
}

impl CachedDiscovery {
    /// How long a failed fetch is remembered before the issuer is asked again.
    pub const RETRY_INTERVAL: Duration = Duration::from_secs(5);

    pub fn new(client: DiscoveryClient) -> Self {
        Self {
            client,
            retry_interval: Self::RETRY_INTERVAL,
            state: Mutex::default(),
        }
    }

    /// Changes how long a failed fetch is remembered (tests use zero).
    #[must_use]
    pub fn with_retry_interval(mut self, interval: Duration) -> Self {
        self.retry_interval = interval;
        self
    }

    pub async fn get(&self) -> Result<Arc<Discovery>, DiscoveryError> {
        let mut state = self.state.lock().await;
        if let Some(doc) = state.doc.clone().filter(|_| !state.stale) {
            return Ok(doc);
        }
        if let Some(err) = state.recent_failure(self.retry_interval) {
            return state.fallback(err);
        }
        match self.client.fetch().await {
            Ok(doc) => {
                let doc = Arc::new(doc);
                *state = DiscoveryState {
                    doc: Some(doc.clone()),
                    ..DiscoveryState::default()
                };
                Ok(doc)
            }
            Err(err) => {
                tracing::warn!(error = %err, "discovery fetch failed");
                state.failure = Some((Instant::now(), err.clone()));
                state.fallback(err)
            }
        }
    }

    /// Marks the document for refetching: an endpoint it names has just failed.
    pub async fn invalidate(&self) {
        self.state.lock().await.stale = true;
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
