//! Request tokens: 32 random bytes, base64url without padding; Postgres stores their SHA-256
//! (decision B8).

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rustdrive_domain::{FileRequest, TokenHash};
use sha2::{Digest, Sha256};

use crate::error::AppError;

/// Bytes in a request token.
pub const TOKEN_BYTES: usize = 32;

/// A new request with the only copy of its token. Its `Debug` leaves the token out, of the
/// URL too: it is a live credential.
#[derive(Clone, PartialEq, Eq)]
pub struct CreatedRequest {
    pub request: FileRequest,
    /// `<public_base_url>/r/<token>`, or `/r/<token>` without a base URL.
    pub url: String,
    pub token: String,
}

impl std::fmt::Debug for CreatedRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let url = self.url.replace(&self.token, "<redacted>");
        f.debug_struct("CreatedRequest")
            .field("request", &self.request)
            .field("url", &url)
            .field("token", &"<redacted>")
            .finish()
    }
}

/// A fresh random token.
pub(super) fn generate() -> Result<[u8; TOKEN_BYTES], AppError> {
    let mut secret = [0u8; TOKEN_BYTES];
    getrandom::fill(&mut secret).map_err(|e| AppError::internal(e.to_string()))?;
    Ok(secret)
}

/// What Postgres stores of `secret`.
pub(super) fn hash(secret: &[u8; TOKEN_BYTES]) -> TokenHash {
    TokenHash(Sha256::digest(secret).into())
}

/// The token as it appears in the URL.
pub(super) fn encode(secret: &[u8; TOKEN_BYTES]) -> String {
    URL_SAFE_NO_PAD.encode(secret)
}

/// The uploader-facing URL of `token`.
pub(super) fn url(base: Option<&str>, token: &str) -> String {
    let base = base.map_or("", |b| b.trim_end_matches('/'));
    format!("{base}/r/{token}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_random_43_characters_and_hash_to_sha256() {
        let (a, b) = (generate().unwrap(), generate().unwrap());
        assert_ne!(a, b);
        assert_eq!(encode(&a).len(), 43);
        assert_eq!(hash(&a), hash(&a));
        assert_ne!(hash(&a), hash(&b));
        assert_ne!(hash(&a).0, a, "the hash is not the token");
    }

    #[test]
    fn the_url_joins_the_base_without_a_double_slash() {
        assert_eq!(url(None, "t"), "/r/t");
        assert_eq!(
            url(Some("https://drive.example/"), "t"),
            "https://drive.example/r/t"
        );
    }
}
