//! Requests to the authorization server's token and revocation endpoints, as a public client
//! (the client ID in the form, no secret).

use std::time::SystemTime;

use reqwest::Response;
use serde::Deserialize;

use super::discovery::ProviderMetadata;
use super::error::AuthError;
use super::tokens::{TokenResponse, TokenSet};

/// Longest error body kept when an answer is not an OAuth error document.
const MAX_BODY_EXCERPT: usize = 512;

/// A public OAuth client of one issuer.
#[derive(Debug, Clone)]
pub struct OidcClient {
    pub(crate) http: reqwest::Client,
    pub(crate) provider: ProviderMetadata,
    pub(crate) client_id: String,
}

/// An OAuth error answer (RFC 6749 section 5.2).
#[derive(Deserialize)]
pub(crate) struct OAuthErrorBody {
    pub(crate) error: String,
    #[serde(default)]
    pub(crate) error_description: Option<String>,
}

impl OidcClient {
    pub fn new(
        http: reqwest::Client,
        provider: ProviderMetadata,
        client_id: impl Into<String>,
    ) -> Self {
        Self {
            http,
            provider,
            client_id: client_id.into(),
        }
    }

    /// A client of `issuer`, its endpoints read from the issuer's OpenID configuration.
    pub async fn discover(
        http: reqwest::Client,
        issuer: &str,
        client_id: impl Into<String>,
    ) -> Result<Self, AuthError> {
        let provider = ProviderMetadata::discover(&http, issuer).await?;
        Ok(Self::new(http, provider, client_id))
    }

    pub fn provider(&self) -> &ProviderMetadata {
        &self.provider
    }

    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    /// Exchanges a refresh token for new tokens. When the answer carries a new refresh token
    /// (rotation), the old one is spent; otherwise the old one is kept. A refused refresh token
    /// is [`AuthError::SessionExpired`].
    pub async fn refresh(&self, tokens: &TokenSet) -> Result<TokenSet, AuthError> {
        let refresh_token = tokens
            .refresh_token
            .as_deref()
            .ok_or(AuthError::SessionExpired)?;
        let form = [
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", &self.client_id),
        ];
        let mut fresh = match self.token_request(&form).await {
            Err(AuthError::OAuth { error, .. }) if error == "invalid_grant" => {
                return Err(AuthError::SessionExpired);
            }
            other => other?,
        };
        if fresh.refresh_token.is_none() {
            fresh.refresh_token.clone_from(&tokens.refresh_token);
        }
        if fresh.scope.is_none() {
            fresh.scope.clone_from(&tokens.scope);
        }
        Ok(fresh)
    }

    /// Revokes a refresh token (RFC 7009). An issuer without a revocation endpoint answers
    /// `Ok(false)`; a revoked or unknown token is not an error (the endpoint answers 200).
    pub async fn revoke_refresh_token(&self, refresh_token: &str) -> Result<bool, AuthError> {
        let Some(endpoint) = &self.provider.revocation_endpoint else {
            return Ok(false);
        };
        let form = [
            ("token", refresh_token),
            ("token_type_hint", "refresh_token"),
            ("client_id", &self.client_id),
        ];
        let response = self.http.post(endpoint).form(&form).send().await?;
        if response.status().is_success() {
            Ok(true)
        } else {
            Err(oauth_error(response).await)
        }
    }

    /// A token request; a success answer becomes a [`TokenSet`].
    pub(crate) async fn token_request(&self, form: &[(&str, &str)]) -> Result<TokenSet, AuthError> {
        let response = self
            .http
            .post(&self.provider.token_endpoint)
            .form(form)
            .send()
            .await?;
        if !response.status().is_success() {
            return Err(oauth_error(response).await);
        }
        let status = response.status().as_u16();
        let body = response.bytes().await?;
        let answer: TokenResponse = serde_json::from_slice(&body)
            .map_err(|e| crate::Error::invalid_response(status, e.to_string()))?;
        answer.into_tokens(SystemTime::now())
    }
}

/// An error answer: [`AuthError::OAuth`] when it is an OAuth error document, else the status
/// and an excerpt of the body.
pub(crate) async fn oauth_error(response: Response) -> AuthError {
    let status = response.status().as_u16();
    let body = match response.bytes().await {
        Ok(body) => body,
        Err(e) => return e.into(),
    };
    match serde_json::from_slice::<OAuthErrorBody>(&body) {
        Ok(oauth) => AuthError::OAuth {
            error: oauth.error,
            description: oauth.error_description,
        },
        Err(_) => AuthError::Http(crate::Error::UnexpectedStatus {
            status,
            body: String::from_utf8_lossy(&body)
                .chars()
                .take(MAX_BODY_EXCERPT)
                .collect(),
        }),
    }
}
