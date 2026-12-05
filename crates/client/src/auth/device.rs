//! The device authorization grant (RFC 8628): ask for a user code, show it, and poll the token
//! endpoint until the user decides.

use std::fmt;
use std::time::Duration;

use serde::Deserialize;
use tokio::time::Instant;

use super::error::AuthError;
use super::oidc::{OidcClient, oauth_error};
use super::tokens::TokenSet;

/// The device-code grant type.
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
/// Polling interval when the authorization server names none (RFC 8628 section 3.2).
const DEFAULT_INTERVAL: Duration = Duration::from_secs(5);
/// Floor of a server-named interval: `0` must not make polling a busy loop.
const MIN_INTERVAL_SECS: u64 = 1;
/// How much a `slow_down` answer lengthens the interval (RFC 8628 section 3.5).
const SLOW_DOWN_STEP: Duration = Duration::from_secs(5);

/// What to show the user. `Debug` never prints the device code, which is a credential.
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct DeviceAuthorization {
    pub device_code: String,
    /// The code the user types at [`verification_uri`](Self::verification_uri).
    pub user_code: String,
    pub verification_uri: String,
    /// The verification URL with the user code filled in, when offered.
    #[serde(default)]
    pub verification_uri_complete: Option<String>,
    /// Lifetime of the codes, in seconds.
    pub expires_in: u64,
    /// Minimum seconds between polls.
    #[serde(default)]
    pub interval: Option<u64>,
}

impl fmt::Debug for DeviceAuthorization {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceAuthorization")
            .field("device_code", &"[redacted]")
            .field("user_code", &self.user_code)
            .field("verification_uri", &self.verification_uri)
            .field("verification_uri_complete", &self.verification_uri_complete)
            .field("expires_in", &self.expires_in)
            .field("interval", &self.interval)
            .finish()
    }
}

/// One poll's answer while the user has not decided yet, or the tokens once approved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DevicePoll {
    /// `authorization_pending`: poll again after the interval.
    Pending,
    /// `slow_down`: poll again, with the interval five seconds longer.
    SlowDown,
    Approved(TokenSet),
}

impl OidcClient {
    /// Starts a device authorization for `scope` (space-separated).
    pub async fn start_device_authorization(
        &self,
        scope: &str,
    ) -> Result<DeviceAuthorization, AuthError> {
        let endpoint = self
            .provider
            .device_authorization_endpoint
            .as_deref()
            .ok_or_else(|| {
                AuthError::Discovery(format!(
                    "{} does not offer the device authorization grant",
                    self.provider.issuer
                ))
            })?;
        let form = [("client_id", self.client_id.as_str()), ("scope", scope)];
        let response = self.http.post(endpoint).form(&form).send().await?;
        if !response.status().is_success() {
            return Err(oauth_error(response).await);
        }
        let status = response.status().as_u16();
        let body = response.bytes().await?;
        serde_json::from_slice(&body)
            .map_err(|e| crate::Error::invalid_response(status, e.to_string()).into())
    }

    /// Asks the token endpoint once whether the user approved. A denial is
    /// [`AuthError::AccessDenied`], an expired code [`AuthError::ExpiredCode`].
    pub async fn poll_device_token(
        &self,
        authorization: &DeviceAuthorization,
    ) -> Result<DevicePoll, AuthError> {
        let form = [
            ("grant_type", DEVICE_GRANT),
            ("device_code", authorization.device_code.as_str()),
            ("client_id", self.client_id.as_str()),
        ];
        match self.token_request(&form).await {
            Ok(tokens) => Ok(DevicePoll::Approved(tokens)),
            Err(AuthError::OAuth { error, description }) => match error.as_str() {
                "authorization_pending" => Ok(DevicePoll::Pending),
                "slow_down" => Ok(DevicePoll::SlowDown),
                "access_denied" => Err(AuthError::AccessDenied),
                "expired_token" => Err(AuthError::ExpiredCode),
                _ => Err(AuthError::OAuth { error, description }),
            },
            Err(other) => Err(other),
        }
    }

    /// Polls at the server's interval until the user decides or the code expires.
    pub async fn wait_for_device_token(
        &self,
        authorization: &DeviceAuthorization,
    ) -> Result<TokenSet, AuthError> {
        let deadline = Instant::now() + Duration::from_secs(authorization.expires_in);
        let mut interval = authorization.interval.map_or(DEFAULT_INTERVAL, |seconds| {
            Duration::from_secs(seconds.max(MIN_INTERVAL_SECS))
        });
        loop {
            tokio::time::sleep(interval).await;
            if Instant::now() >= deadline {
                return Err(AuthError::ExpiredCode);
            }
            match self.poll_device_token(authorization).await? {
                DevicePoll::Pending => {}
                DevicePoll::SlowDown => interval += SLOW_DOWN_STEP,
                DevicePoll::Approved(tokens) => return Ok(tokens),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_hides_the_device_code() {
        let authorization = DeviceAuthorization {
            device_code: "secret-device-code".into(),
            user_code: "ABCD-EFGH".into(),
            verification_uri: "https://id.example.com/device".into(),
            verification_uri_complete: None,
            expires_in: 600,
            interval: Some(5),
        };
        let debug = format!("{authorization:?}");
        assert!(!debug.contains("secret-device-code"), "{debug}");
        assert!(debug.contains("ABCD-EFGH"));
    }
}
