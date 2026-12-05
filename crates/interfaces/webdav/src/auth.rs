//! HTTP Basic with an app password (task 3.1, decisions C2, C5 and C12 of D-4a.6): the
//! username is the app password's key ID, the password its secret. Verifying, caching and the
//! failure limits are the credential authenticator's.
//!
//! The client address (for the per-IP failure limit) follows the API's trusted-proxy rules
//! ([`crate::tls::client_ip`]). The request ID follows the API's rule: a client's
//! `X-Request-Id` of at most 64 alphanumerics, `-`, `_` and `.`, else a generated UUID, so
//! every audit row of a WebDAV request carries one.

use axum::extract::Request;
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderMap, HeaderValue};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rustdrive_application::credentials::Principal;
use rustdrive_application::ports::Presented;
use rustdrive_application::{AppError, ErrorCode};
use rustdrive_domain::CredentialSecret;
use uuid::Uuid;

use crate::handler::DavGateway;
use crate::tls;

const REQUEST_ID: &str = "x-request-id";
/// Longest request ID taken from a client; longer ones are replaced (the API's limit).
const MAX_REQUEST_ID: usize = 64;

/// The principal of the request's Basic credentials; a missing or malformed header is
/// `unauthenticated`.
///
/// Everything is read from the request before the first `await`: the request body is not
/// `Sync`, so the request cannot be held across one.
pub fn authenticate(
    gateway: &DavGateway,
    req: &Request,
) -> impl Future<Output = Result<Principal, AppError>> + Send + use<> {
    let credentials = gateway.credentials.clone();
    let basic = basic(req.headers());
    let client_ip = tls::client_ip(gateway.trusted(), req);
    let request_id = request_id(req.headers());
    async move {
        let (key_id, password) = basic.ok_or_else(|| {
            AppError::new(ErrorCode::Unauthenticated, "Basic credentials required")
        })?;
        let presented = Presented { key_id, client_ip };
        let principal = credentials
            .basic(&presented, &CredentialSecret::presented(password))
            .await?;
        Ok(principal.for_request(Some(request_id)))
    }
}

/// The request's ID, for correlating logs and audit rows: the client's `X-Request-Id` when it
/// is short and plain (so it cannot inject text into logs), else a new UUID.
fn request_id(headers: &HeaderMap) -> String {
    headers
        .get(REQUEST_ID)
        .map(HeaderValue::as_bytes)
        .filter(|id| is_acceptable(id))
        .and_then(|id| std::str::from_utf8(id).ok())
        .map_or_else(|| Uuid::new_v4().to_string(), str::to_owned)
}

fn is_acceptable(id: &[u8]) -> bool {
    !id.is_empty()
        && id.len() <= MAX_REQUEST_ID
        && id
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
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
    fn plain_client_request_ids_are_kept_and_others_replaced() {
        let mut map = HeaderMap::new();
        let generated = request_id(&map);
        assert!(Uuid::parse_str(&generated).is_ok(), "{generated}");
        map.insert(REQUEST_ID, HeaderValue::from_static("req-1.a_B"));
        assert_eq!(request_id(&map), "req-1.a_B");
        let long = "x".repeat(MAX_REQUEST_ID + 1);
        for rejected in ["a b", "a\"=1", "<x>", long.as_str()] {
            map.insert(REQUEST_ID, HeaderValue::from_str(rejected).unwrap());
            let id = request_id(&map);
            assert!(Uuid::parse_str(&id).is_ok(), "{rejected:?} gave {id}");
        }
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
