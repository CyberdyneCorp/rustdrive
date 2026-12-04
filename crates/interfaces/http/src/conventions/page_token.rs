//! Signed page tokens: the client-facing form of a repository's [`PageCursor`].
//!
//! A token is `hex(payload ‖ tag)`, where the payload is a format version, the expiry (Unix
//! seconds) and the cursor, and the tag is the first 16 bytes of
//! `HMAC-SHA256(api.signing_key, label ‖ tenant ‖ binding ‖ payload)`. The tenant and the
//! [`QueryBinding`] (the listing and its filters) are not in the token: they come from the
//! request that presents it, so a token only verifies for the tenant and query that received it.
//!
//! A token that does not verify answers 400 `invalid_request`; a verified but expired one
//! answers 410 `cursor_expired`.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use hmac::{Hmac, KeyInit, Mac};
use rustdrive_application::ports::page::PageCursor;
use rustdrive_application::{AppError, ErrorCode};
use rustdrive_domain::{TenantId, Timestamp};
use sha2::Sha256;

use crate::error::ApiError;

type HmacSha256 = Hmac<Sha256>;

const LABEL: &[u8] = b"rustdrive/v1/page-token";
const VERSION: u8 = 1;
/// Version byte plus the expiry.
const HEADER_LEN: usize = 1 + 8;
const TAG_LEN: usize = 16;
/// Longest cursor a token may carry: [`PageTokens::sign`] refuses longer cursors (a repository
/// bug), and longer tokens are rejected before any MAC work.
pub const MAX_CURSOR_LEN: usize = 1024;

/// How long a page token stays valid by default.
pub const DEFAULT_TTL: Duration = Duration::from_hours(24);

/// What a page token is bound to besides the tenant: the listing and the parameters that
/// select its rows (not `pageSize`, which may change between pages).
///
/// ```ignore
/// let binding = QueryBinding::new("files.list")
///     .param("parentId", &parent.to_string())
///     .param("orderBy", "name");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryBinding(Vec<u8>);

impl QueryBinding {
    /// A binding for the listing named `operation` (e.g. `files.list`).
    pub fn new(operation: &str) -> Self {
        Self(Vec::new()).part(operation.as_bytes())
    }

    /// Adds a parameter. Parts are length-prefixed, so no two parameter lists collide.
    #[must_use]
    pub fn param(self, name: &str, value: &str) -> Self {
        self.part(name.as_bytes()).part(value.as_bytes())
    }

    fn part(mut self, bytes: &[u8]) -> Self {
        let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        self.0.extend_from_slice(&len.to_be_bytes());
        self.0.extend_from_slice(bytes);
        self
    }
}

/// Signs and verifies page tokens with the shared `api.signing_key`.
///
/// Reach it from a handler as an extractor: the router installs it as a request extension.
#[derive(Clone)]
pub struct PageTokens {
    mac: Arc<HmacSha256>,
    ttl: Duration,
}

impl fmt::Debug for PageTokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PageTokens")
            .field("ttl", &self.ttl)
            .finish_non_exhaustive()
    }
}

impl PageTokens {
    /// Shortest configured key accepted (the HMAC-SHA256 output size). Callers that load a
    /// key from configuration check it; [`Self::new`] itself takes any key, for tests.
    pub const MIN_KEY_LEN: usize = 32;

    /// Tokens signed with `key`. Every api node must use the same key.
    pub fn new(key: &[u8]) -> Self {
        let mac = <HmacSha256 as KeyInit>::new_from_slice(key).expect("HMAC accepts any key");
        Self {
            mac: Arc::new(mac),
            ttl: DEFAULT_TTL,
        }
    }

    /// Tokens signed with a random key: they do not survive a restart and only verify on this
    /// process. For tests and single-node development only.
    pub fn ephemeral() -> Self {
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).expect("the OS random source is available");
        Self::new(&key)
    }

    /// Changes how long new tokens stay valid.
    #[must_use]
    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    /// The token for `cursor`, valid from `now` for the configured TTL. A cursor longer than
    /// [`MAX_CURSOR_LEN`] could never verify, so it is an internal error.
    pub fn sign(
        &self,
        tenant: TenantId,
        binding: &QueryBinding,
        cursor: &PageCursor,
        now: Timestamp,
    ) -> Result<String, AppError> {
        if cursor.0.len() > MAX_CURSOR_LEN {
            return Err(AppError::internal("page cursor longer than MAX_CURSOR_LEN"));
        }
        let expires = now + self.ttl;
        let mut payload = Vec::with_capacity(HEADER_LEN + cursor.0.len() + TAG_LEN);
        payload.push(VERSION);
        payload.extend_from_slice(&expires.unix_timestamp().to_be_bytes());
        payload.extend_from_slice(cursor.0.as_bytes());
        let tag = self.tag(tenant, binding, &payload).finalize().into_bytes();
        payload.extend_from_slice(&tag[..TAG_LEN]);
        Ok(hex::encode(payload))
    }

    /// The cursor inside `token`: 400 unless this key signed it for `tenant` and `binding`,
    /// 410 `cursor_expired` once it has expired.
    pub fn verify(
        &self,
        tenant: TenantId,
        binding: &QueryBinding,
        token: &str,
        now: Timestamp,
    ) -> Result<PageCursor, ApiError> {
        let bytes = decode(token).ok_or_else(invalid)?;
        let (payload, tag) = bytes.split_at(bytes.len() - TAG_LEN);
        self.tag(tenant, binding, payload)
            .verify_truncated_left(tag)
            .map_err(|_| invalid())?;
        let (expires, cursor) = parse_payload(payload).ok_or_else(invalid)?;
        if now.unix_timestamp() >= expires {
            return Err(ApiError::new(
                ErrorCode::CursorExpired,
                "the page token has expired; start the listing again",
            ));
        }
        Ok(PageCursor(cursor))
    }

    /// The optional `pageToken` of a request: `None` for the first page.
    pub fn verify_opt(
        &self,
        tenant: TenantId,
        binding: &QueryBinding,
        token: Option<&str>,
        now: Timestamp,
    ) -> Result<Option<PageCursor>, ApiError> {
        token
            .filter(|t| !t.is_empty())
            .map(|t| self.verify(tenant, binding, t, now))
            .transpose()
    }

    fn tag(&self, tenant: TenantId, binding: &QueryBinding, payload: &[u8]) -> HmacSha256 {
        let mut mac = (*self.mac).clone();
        mac.update(LABEL);
        mac.update(tenant.as_uuid().as_bytes());
        mac.update(&binding.0);
        mac.update(payload);
        mac
    }
}

fn invalid() -> ApiError {
    ApiError::new(
        ErrorCode::InvalidRequest,
        "the page token is invalid for this request",
    )
}

/// Hex-decodes a token of plausible length.
fn decode(token: &str) -> Option<Vec<u8>> {
    let max = 2 * (HEADER_LEN + MAX_CURSOR_LEN + TAG_LEN);
    if token.len() > max {
        return None;
    }
    let bytes = hex::decode(token).ok()?;
    (bytes.len() >= HEADER_LEN + TAG_LEN).then_some(bytes)
}

/// Expiry and cursor of an authenticated payload.
fn parse_payload(payload: &[u8]) -> Option<(i64, String)> {
    let (header, cursor) = payload.split_at(HEADER_LEN);
    if header[0] != VERSION {
        return None;
    }
    let expires = i64::from_be_bytes(header[1..].try_into().ok()?);
    let cursor = String::from_utf8(cursor.to_vec()).ok()?;
    Some((expires, cursor))
}

impl<S: Send + Sync> FromRequestParts<S> for PageTokens {
    type Rejection = ApiError;

    fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> impl Future<Output = Result<Self, ApiError>> + Send {
        let tokens = parts.extensions.get::<Self>().cloned().ok_or_else(|| {
            ApiError(AppError::internal(
                "page tokens are not installed on this router",
            ))
        });
        std::future::ready(tokens)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn now() -> Timestamp {
        Timestamp::from_unix_timestamp(1_796_000_000).unwrap()
    }

    fn tenant(n: u128) -> TenantId {
        TenantId::from_uuid(Uuid::from_u128(n))
    }

    fn binding() -> QueryBinding {
        QueryBinding::new("files.list").param("parentId", "p1")
    }

    fn signed(tokens: &PageTokens) -> String {
        tokens
            .sign(
                tenant(1),
                &binding(),
                &PageCursor("name:b|id:7".into()),
                now(),
            )
            .unwrap()
    }

    fn code(result: Result<PageCursor, ApiError>) -> ErrorCode {
        result.unwrap_err().code()
    }

    #[test]
    fn round_trip_returns_the_cursor() {
        let tokens = PageTokens::new(b"k");
        let token = signed(&tokens);
        let cursor = tokens.verify(tenant(1), &binding(), &token, now()).unwrap();
        assert_eq!(cursor, PageCursor("name:b|id:7".into()));
        assert!(
            !token.contains("name"),
            "the cursor is not readable as text"
        );
    }

    #[test]
    fn a_flipped_bit_anywhere_is_rejected() {
        let tokens = PageTokens::new(b"k");
        let token = signed(&tokens);
        for i in 0..token.len() {
            let mut bytes = token.clone().into_bytes();
            bytes[i] = if bytes[i] == b'0' { b'1' } else { b'0' };
            let tampered = String::from_utf8(bytes).unwrap();
            let result = tokens.verify(tenant(1), &binding(), &tampered, now());
            assert_eq!(code(result), ErrorCode::InvalidRequest, "position {i}");
        }
    }

    #[test]
    fn garbage_and_truncated_tokens_are_rejected() {
        let tokens = PageTokens::new(b"k");
        let token = signed(&tokens);
        let long = "0".repeat(10_000);
        for bad in ["", "zz", "00", &token[..token.len() - 2], &long] {
            let result = tokens.verify(tenant(1), &binding(), bad, now());
            assert_eq!(code(result), ErrorCode::InvalidRequest, "{bad:?}");
        }
    }

    #[test]
    fn tokens_are_bound_to_tenant_query_and_key() {
        let tokens = PageTokens::new(b"k");
        let token = signed(&tokens);
        let other_query = QueryBinding::new("files.list").param("parentId", "p2");
        let cases = [
            tokens.verify(tenant(2), &binding(), &token, now()),
            tokens.verify(tenant(1), &other_query, &token, now()),
            PageTokens::new(b"other").verify(tenant(1), &binding(), &token, now()),
        ];
        for result in cases {
            assert_eq!(code(result), ErrorCode::InvalidRequest);
        }
    }

    #[test]
    fn bindings_do_not_collide_across_parameter_boundaries() {
        let a = QueryBinding::new("x").param("ab", "c");
        let b = QueryBinding::new("x").param("a", "bc");
        assert_ne!(a, b);
    }

    #[test]
    fn cursors_up_to_the_limit_sign_and_longer_ones_are_refused() {
        let tokens = PageTokens::new(b"k");
        let sign = |len: usize| {
            let cursor = PageCursor("c".repeat(len));
            tokens.sign(tenant(1), &binding(), &cursor, now())
        };
        let token = sign(MAX_CURSOR_LEN).unwrap();
        let cursor = tokens.verify(tenant(1), &binding(), &token, now()).unwrap();
        assert_eq!(cursor.0.len(), MAX_CURSOR_LEN);
        assert_eq!(
            sign(MAX_CURSOR_LEN + 1).unwrap_err().code(),
            ErrorCode::Internal
        );
    }

    #[test]
    fn expired_tokens_answer_cursor_expired() {
        let tokens = PageTokens::new(b"k").with_ttl(Duration::from_secs(60));
        let token = signed(&tokens);
        let later = now() + Duration::from_secs(59);
        assert!(tokens.verify(tenant(1), &binding(), &token, later).is_ok());
        let expired = now() + Duration::from_secs(60);
        let result = tokens.verify(tenant(1), &binding(), &token, expired);
        assert_eq!(code(result), ErrorCode::CursorExpired);
    }

    #[test]
    fn an_absent_or_empty_token_means_the_first_page() {
        let tokens = PageTokens::ephemeral();
        assert_eq!(
            tokens
                .verify_opt(tenant(1), &binding(), None, now())
                .unwrap(),
            None
        );
        assert_eq!(
            tokens
                .verify_opt(tenant(1), &binding(), Some(""), now())
                .unwrap(),
            None
        );
    }

    #[test]
    fn ephemeral_keys_differ() {
        let token = signed(&PageTokens::ephemeral());
        let result = PageTokens::ephemeral().verify(tenant(1), &binding(), &token, now());
        assert_eq!(code(result), ErrorCode::InvalidRequest);
    }

    #[test]
    fn debug_does_not_show_the_key() {
        let debug = format!("{:?}", PageTokens::new(b"hunter2"));
        assert!(!debug.contains("hunter2"), "{debug}");
    }
}
