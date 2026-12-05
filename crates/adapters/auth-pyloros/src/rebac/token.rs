//! The service client's access token: client credentials at the token URL that
//! `openapi/rebac.yaml` documents, cached until most of its lifetime has passed.

use std::time::Duration;

use rustdrive_application::ports::RebacError;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use tokio::sync::Mutex;
use tokio::time::Instant;

use super::wire::status_error;

/// The scopes the adapter needs: checks, lookups and relationship writes.
pub const SCOPES: &str = "rebac:check rebac:read rebac:manage";
/// Lifetime assumed when the token response names none.
const DEFAULT_LIFETIME: Duration = Duration::from_secs(60);
/// Longest lifetime believed: a token endpoint naming more is treated as naming this.
const MAX_LIFETIME: Duration = Duration::from_hours(24);

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: Option<u64>,
}

#[derive(Debug)]
struct Cached {
    token: SecretString,
    refresh_at: Instant,
}

/// One token shared by every call. The lock makes concurrent callers wait for a single
/// refresh instead of each asking for a token.
#[derive(Debug)]
pub struct TokenSource {
    http: reqwest::Client,
    url: String,
    client_id: String,
    client_secret: SecretString,
    /// The scopes asked for: [`SCOPES`] unless [`Self::with_scopes`] says otherwise.
    scopes: &'static str,
    cached: Mutex<Option<Cached>>,
}

impl TokenSource {
    pub fn new(
        http: reqwest::Client,
        base_url: &str,
        client_id: String,
        client_secret: SecretString,
    ) -> Self {
        Self {
            http,
            url: format!("{base_url}/api/v1/auth/oauth2/token"),
            client_id,
            client_secret,
            scopes: SCOPES,
            cached: Mutex::new(None),
        }
    }

    /// The same source asking for `scopes` instead (the role directory's `roles:read`).
    #[must_use]
    pub fn with_scopes(mut self, scopes: &'static str) -> Self {
        self.scopes = scopes;
        self
    }

    /// A token valid for a while yet: the cached one, or a fresh one.
    pub async fn get(&self) -> Result<SecretString, RebacError> {
        let mut cached = self.cached.lock().await;
        if let Some(c) = cached.as_ref().filter(|c| Instant::now() < c.refresh_at) {
            return Ok(c.token.clone());
        }
        let fresh = self.fetch().await?;
        let token = fresh.token.clone();
        *cached = Some(fresh);
        Ok(token)
    }

    /// Drops `rejected` after Pyloros refused it (401), unless another caller already replaced
    /// it.
    pub async fn invalidate(&self, rejected: &SecretString) {
        let mut cached = self.cached.lock().await;
        if cached
            .as_ref()
            .is_some_and(|c| c.token.expose_secret() == rejected.expose_secret())
        {
            *cached = None;
        }
    }

    async fn fetch(&self) -> Result<Cached, RebacError> {
        let response = self
            .http
            .post(&self.url)
            .basic_auth(&self.client_id, Some(self.client_secret.expose_secret()))
            .form(&[("grant_type", "client_credentials"), ("scope", self.scopes)])
            .send()
            .await
            .map_err(|e| RebacError::Unavailable(format!("token request: {}", e.without_url())))?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(status_error("token request", status, &body));
        }
        let body: TokenResponse = response
            .json()
            .await
            .map_err(|e| RebacError::Unavailable(format!("token response: {e}")))?;
        let lifetime = body
            .expires_in
            .map_or(DEFAULT_LIFETIME, Duration::from_secs);
        Ok(Cached {
            token: SecretString::from(body.access_token),
            refresh_at: Instant::now() + refresh_after(lifetime),
        })
    }
}

/// Refreshes after 90% of the lifetime (at most [`MAX_LIFETIME`]), so a token never expires
/// in flight and an absurd `expires_in` cannot overflow the clock.
fn refresh_after(lifetime: Duration) -> Duration {
    lifetime.min(MAX_LIFETIME).mul_f64(0.9)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_refreshed_before_it_expires() {
        assert_eq!(
            refresh_after(Duration::from_hours(1)),
            Duration::from_mins(54)
        );
        assert!(refresh_after(Duration::ZERO).is_zero());
    }

    #[test]
    fn an_absurd_lifetime_is_capped() {
        let refresh = refresh_after(Duration::from_secs(u64::MAX));
        assert_eq!(refresh, refresh_after(MAX_LIFETIME));
        let _ = Instant::now() + refresh;
    }
}
