//! HTTP Basic with an app password (task 3.1, decisions C2, C5 and C12 of D-4a.6): the
//! username is the app password's key ID, the password its secret. Verifying, caching and the
//! failure limits are the credential authenticator's.
//!
//! W2-DAV owns this file (the client address for the failure limits, request IDs).

use axum::http::HeaderMap;
use axum::http::header::AUTHORIZATION;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rustdrive_application::credentials::Principal;
use rustdrive_application::ports::Presented;
use rustdrive_application::{AppError, ErrorCode};
use rustdrive_domain::CredentialSecret;

use crate::handler::DavGateway;

/// The principal of the request's Basic credentials; a missing or malformed header is
/// `unauthenticated`.
pub async fn authenticate(
    gateway: &DavGateway,
    headers: &HeaderMap,
) -> Result<Principal, AppError> {
    let (key_id, password) = basic(headers)
        .ok_or_else(|| AppError::new(ErrorCode::Unauthenticated, "Basic credentials required"))?;
    let presented = Presented {
        key_id,
        client_ip: None,
    };
    gateway
        .credentials
        .basic(&presented, &CredentialSecret::presented(password))
        .await
}

/// The username and password of an `Authorization: Basic` header.
fn basic(headers: &HeaderMap) -> Option<(String, String)> {
    let value = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let (scheme, encoded) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let decoded = String::from_utf8(STANDARD.decode(encoded.trim()).ok()?).ok()?;
    let (user, password) = decoded.split_once(':')?;
    Some((user.to_owned(), password.to_owned()))
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    fn headers(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_str(value).unwrap());
        headers
    }

    #[test]
    fn basic_credentials_are_split_at_the_first_colon() {
        let encoded = STANDARD.encode("RDKABC:pa:ss");
        assert_eq!(
            basic(&headers(&format!("basic {encoded}"))),
            Some(("RDKABC".into(), "pa:ss".into()))
        );
    }

    #[test]
    fn other_schemes_and_garbage_are_no_credentials() {
        assert_eq!(basic(&HeaderMap::new()), None);
        assert_eq!(basic(&headers("Bearer abc")), None);
        assert_eq!(basic(&headers("Basic !!!")), None);
        assert_eq!(
            basic(&headers(&format!("Basic {}", STANDARD.encode("nocolon")))),
            None
        );
    }
}
