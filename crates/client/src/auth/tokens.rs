//! Tokens as the token endpoint returns them and as the token store keeps them.

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::error::AuthError;

/// An access token and what comes with it. `Debug` never prints a token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenSet {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// When the access token expires, in seconds since the Unix epoch; `None` when the
    /// authorization server did not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    /// The granted scopes, space-separated, when the authorization server named them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

impl fmt::Debug for TokenSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenSet")
            .field("access_token", &"[redacted]")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[redacted]"),
            )
            .field("expires_at", &self.expires_at)
            .field("scope", &self.scope)
            .finish()
    }
}

impl TokenSet {
    /// Whether the access token expires within `margin` of `now`. A token without an expiry is
    /// taken as valid; the server's 401 is the backstop.
    pub fn expires_within(&self, now: SystemTime, margin: Duration) -> bool {
        self.expires_at
            .is_some_and(|at| unix_seconds(now).saturating_add(margin.as_secs()) >= at)
    }
}

/// A signed-in session, as the token store keeps it: enough to call the server and to refresh
/// its tokens without discovering the server again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    /// The Rustdrive server's base URL, normalized by [`server_key`](super::server_key).
    pub server: String,
    pub issuer: String,
    pub client_id: String,
    pub tokens: TokenSet,
}

/// A successful token endpoint answer (RFC 6749 section 5.1).
#[derive(Deserialize)]
pub(crate) struct TokenResponse {
    access_token: String,
    token_type: String,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    scope: Option<String>,
}

impl TokenResponse {
    /// The token set it grants, its expiry counted from `now`. Only bearer tokens are usable.
    pub(crate) fn into_tokens(self, now: SystemTime) -> Result<TokenSet, AuthError> {
        if !self.token_type.eq_ignore_ascii_case("bearer") {
            return Err(AuthError::Discovery(format!(
                "the token endpoint issued a `{}` token, not a bearer token",
                self.token_type
            )));
        }
        Ok(TokenSet {
            access_token: self.access_token,
            refresh_token: self.refresh_token,
            expires_at: self
                .expires_in
                .map(|secs| unix_seconds(now).saturating_add(secs)),
            scope: self.scope,
        })
    }
}

pub(crate) fn unix_seconds(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(token_type: &str, expires_in: Option<u64>) -> TokenResponse {
        TokenResponse {
            access_token: "access".into(),
            token_type: token_type.into(),
            expires_in,
            refresh_token: Some("refresh".into()),
            scope: Some("openid".into()),
        }
    }

    #[test]
    fn expiry_counts_from_the_answer() {
        let now = UNIX_EPOCH + Duration::from_secs(1_000);
        let tokens = response("Bearer", Some(300)).into_tokens(now).unwrap();
        assert_eq!(tokens.expires_at, Some(1_300));
        assert!(!tokens.expires_within(now, Duration::from_secs(60)));
        assert!(tokens.expires_within(now + Duration::from_secs(240), Duration::from_secs(60)));
    }

    #[test]
    fn a_token_without_expiry_never_looks_expired() {
        let tokens = response("bearer", None).into_tokens(UNIX_EPOCH).unwrap();
        assert!(!tokens.expires_within(SystemTime::now(), Duration::from_secs(60)));
    }

    #[test]
    fn only_bearer_tokens_are_accepted() {
        assert!(matches!(
            response("DPoP", Some(1)).into_tokens(UNIX_EPOCH),
            Err(AuthError::Discovery(_))
        ));
    }

    #[test]
    fn debug_never_prints_tokens() {
        let tokens = response("Bearer", Some(1)).into_tokens(UNIX_EPOCH).unwrap();
        let debug = format!("{tokens:?}");
        assert!(!debug.contains("\"access\""), "{debug}");
        assert!(!debug.contains("\"refresh\""), "{debug}");
        assert!(debug.contains("[redacted]"));
    }
}
