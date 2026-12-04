//! Pyloros identity adapter (decision D5).
//!
//! Phase 0 ships only the readiness probe on the issuer's `OpenID` discovery document. Token
//! verification (`JWKS`) and the `ReBAC` client arrive in phases 1 and 2.

use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::{HealthProbe, ProbeError};
use serde::Deserialize;

/// Checks that the issuer publishes a discovery document naming itself as issuer.
#[derive(Debug, Clone)]
pub struct DiscoveryProbe {
    issuer: String,
    http: reqwest::Client,
}

#[derive(Deserialize)]
struct Discovery {
    issuer: String,
}

impl DiscoveryProbe {
    pub fn new(issuer: &str) -> Result<Self, reqwest::Error> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(3))
            .build()?;
        Ok(Self {
            issuer: issuer.trim_end_matches('/').to_owned(),
            http,
        })
    }

    fn discovery_url(&self) -> String {
        format!("{}/.well-known/openid-configuration", self.issuer)
    }
}

#[async_trait]
impl HealthProbe for DiscoveryProbe {
    fn name(&self) -> &'static str {
        "identity_provider"
    }

    async fn check(&self) -> Result<(), ProbeError> {
        let response = self
            .http
            .get(self.discovery_url())
            .send()
            .await
            .map_err(|e| ProbeError(format!("discovery request failed: {}", e.without_url())))?;
        if !response.status().is_success() {
            return Err(ProbeError(format!(
                "discovery returned {}",
                response.status()
            )));
        }
        let doc: Discovery = response
            .json()
            .await
            .map_err(|_| ProbeError("discovery document is not valid JSON".into()))?;
        if doc.issuer.trim_end_matches('/') != self.issuer {
            return Err(ProbeError(
                "discovery document names a different issuer".into(),
            ));
        }
        Ok(())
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
        let doc: HashMap<&str, String> =
            [("issuer", issuer_in_doc.unwrap_or(&base).to_owned())].into();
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
}
