//! The credential of the public routes (`/v1/s/{token}`, `/v1/r/{token}`): the token in the
//! path, not a bearer token (decision B8).
//!
//! A token is 32 random bytes, base64url without padding (43 characters). Anything else in the
//! path is answered 404, exactly like an unknown token, so the shape of the path reveals
//! nothing. The extractor also carries what rate limits and password checks need: the link
//! password header and the client's IP address. It does not look the token up; the use case
//! hashes it and resolves it locally.

use std::fmt;
use std::net::{IpAddr, SocketAddr};

use axum::extract::{ConnectInfo, FromRequestParts, Path};
use axum::http::request::Parts;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rustdrive_api_types::headers;
use rustdrive_application::AppError;

use crate::client_ip::ClientIp;
use crate::error::ApiError;

/// Bytes in a link or file-request token.
pub const TOKEN_BYTES: usize = 32;

/// A well-formed public token with the request details its use case needs.
pub struct PublicToken {
    secret: [u8; TOKEN_BYTES],
    /// The `Rustdrive-Link-Password` header, if sent.
    pub password: Option<String>,
    /// The client address: [`ClientIp`] when `client_ip::layer` resolved it (honoring
    /// `api.trusted_proxies`), else the peer address. `None` only when the router runs without
    /// connection info, as in `oneshot` tests; [`crate::serve`] always records it.
    pub client_ip: Option<IpAddr>,
}

impl PublicToken {
    /// The raw token bytes; hash them before any lookup, never log them.
    pub fn secret(&self) -> &[u8; TOKEN_BYTES] {
        &self.secret
    }

    /// Decodes a path segment; `None` unless it is exactly 32 base64url bytes.
    pub fn parse(segment: &str) -> Option<[u8; TOKEN_BYTES]> {
        URL_SAFE_NO_PAD.decode(segment).ok()?.try_into().ok()
    }
}

impl fmt::Debug for PublicToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PublicToken")
            .field("password", &self.password.as_ref().map(|_| "[redacted]"))
            .field("client_ip", &self.client_ip)
            .finish_non_exhaustive()
    }
}

impl<S: Send + Sync> FromRequestParts<S> for PublicToken {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let Path(segment) = Path::<String>::from_request_parts(parts, state)
            .await
            .map_err(|_| ApiError(AppError::not_found()))?;
        let secret = Self::parse(&segment).ok_or_else(|| ApiError(AppError::not_found()))?;
        let password = parts
            .headers
            .get(headers::LINK_PASSWORD)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let client_ip = parts
            .extensions
            .get::<ClientIp>()
            .map(|ClientIp(ip)| *ip)
            .or_else(|| {
                parts
                    .extensions
                    .get::<ConnectInfo<SocketAddr>>()
                    .map(|ConnectInfo(addr)| addr.ip())
            });
        Ok(Self {
            secret,
            password,
            client_ip,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_32_byte_base64url_tokens_parse() {
        let token = URL_SAFE_NO_PAD.encode([7u8; TOKEN_BYTES]);
        assert_eq!(token.len(), 43);
        assert_eq!(PublicToken::parse(&token), Some([7u8; TOKEN_BYTES]));
        assert_eq!(PublicToken::parse(&token[..42]), None);
        assert_eq!(PublicToken::parse(&URL_SAFE_NO_PAD.encode([7u8; 31])), None);
        assert_eq!(PublicToken::parse("not a token!"), None);
        let padded = base64::engine::general_purpose::URL_SAFE.encode([7u8; TOKEN_BYTES]);
        assert_eq!(PublicToken::parse(&padded), None);
    }

    #[test]
    fn debug_output_hides_the_secret_and_password() {
        let t = PublicToken {
            secret: [9; TOKEN_BYTES],
            password: Some("hunter2".into()),
            client_ip: None,
        };
        let shown = format!("{t:?}");
        assert!(
            !shown.contains("hunter2") && !shown.contains('9'),
            "{shown}"
        );
    }
}
