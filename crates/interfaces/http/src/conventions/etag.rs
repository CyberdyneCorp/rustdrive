//! Entity tags and conditional requests (RFC 9110 section 13).
//!
//! - Handlers tag what they return with [`Tagged`] (or set `ETag` themselves); a node's tag is
//!   [`EntityTag::for_revision`].
//! - Reads: [`middleware`] evaluates `If-Match` and `If-None-Match` on `GET` and `HEAD` against
//!   the response's `ETag`, answering 412 `precondition_failed` or 304 with no body. A streamed
//!   body is dropped unread.
//! - Writes: the change must not happen when `If-Match` fails, so the handler takes an
//!   [`IfMatch`] and calls [`IfMatch::check`] with the current tag inside the use case's
//!   transaction, before it applies anything.

use std::fmt;

use axum::extract::{FromRequestParts, Request};
use axum::http::header::{CACHE_CONTROL, CONTENT_LOCATION, ETAG, IF_MATCH, IF_NONE_MATCH, VARY};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use rustdrive_application::ErrorCode;
use uuid::Uuid;

use crate::error::ApiError;

/// An entity tag: an opaque string, strong unless marked weak (`W/`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityTag {
    weak: bool,
    opaque: String,
}

impl EntityTag {
    /// A strong tag; `None` unless `opaque` consists of characters allowed in a tag.
    pub fn strong(opaque: impl Into<String>) -> Option<Self> {
        let opaque = opaque.into();
        opaque.bytes().all(is_etagc).then_some(Self {
            weak: false,
            opaque,
        })
    }

    /// The tag of a resource identified by `id` at `revision` (a node's revision increases on
    /// every change of its state).
    pub fn for_revision(id: Uuid, revision: u64) -> Self {
        Self {
            weak: false,
            opaque: format!("{}-{revision}", id.simple()),
        }
    }

    pub fn is_weak(&self) -> bool {
        self.weak
    }

    /// RFC 9110 strong comparison: both strong and the same opaque string.
    pub fn strong_eq(&self, other: &Self) -> bool {
        !self.weak && !other.weak && self.opaque == other.opaque
    }

    /// RFC 9110 weak comparison: the same opaque string.
    pub fn weak_eq(&self, other: &Self) -> bool {
        self.opaque == other.opaque
    }

    /// The tag as an `ETag` header value.
    pub fn header_value(&self) -> HeaderValue {
        HeaderValue::from_str(&self.to_string()).expect("tags hold only header-safe characters")
    }

    /// Parses one tag (an `ETag` header value).
    pub fn parse(value: &str) -> Option<Self> {
        match parse_list(value)?.as_slice() {
            [tag] => Some(tag.clone()),
            _ => None,
        }
    }
}

impl fmt::Display for EntityTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let prefix = if self.weak { "W/" } else { "" };
        write!(f, "{prefix}\"{}\"", self.opaque)
    }
}

/// `etagc = %x21 / %x23-7E / obs-text`.
/// RFC 9110 `etagc` without `obs-text`: visible ASCII except `"`. Header values built from
/// strings only allow visible ASCII, and a tag must always become a header.
fn is_etagc(b: u8) -> bool {
    b == 0x21 || (0x23..=0x7E).contains(&b)
}

/// Parses `#entity-tag`: comma-separated tags with optional whitespace. Commas may appear
/// inside a tag, so the list is scanned rather than split.
fn parse_list(value: &str) -> Option<Vec<EntityTag>> {
    let mut tags = Vec::new();
    let mut rest = value.trim_start_matches([' ', '\t', ',']);
    while !rest.is_empty() {
        let (tag, after) = parse_one(rest)?;
        tags.push(tag);
        let after = after.trim_start_matches([' ', '\t']);
        if !(after.is_empty() || after.starts_with(',')) {
            return None;
        }
        rest = after.trim_start_matches([' ', '\t', ',']);
    }
    (!tags.is_empty()).then_some(tags)
}

/// One tag at the start of `input`, and what follows it.
fn parse_one(input: &str) -> Option<(EntityTag, &str)> {
    let (weak, quoted) = match input.strip_prefix("W/") {
        Some(rest) => (true, rest),
        None => (false, input),
    };
    let body = quoted.strip_prefix('"')?;
    let end = body.find('"')?;
    let opaque = &body[..end];
    if !opaque.bytes().all(is_etagc) {
        return None;
    }
    let tag = EntityTag {
        weak,
        opaque: opaque.to_owned(),
    };
    Some((tag, &body[end + 1..]))
}

/// The value of `If-Match` or `If-None-Match`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Condition {
    /// `*`: any current representation.
    Any,
    Tags(Vec<EntityTag>),
}

impl Condition {
    pub fn parse(value: &str) -> Option<Self> {
        if value.trim() == "*" {
            Some(Self::Any)
        } else {
            parse_list(value).map(Self::Tags)
        }
    }

    /// `If-Match` semantics: strong comparison.
    pub fn matches_strong(&self, current: &EntityTag) -> bool {
        match self {
            Self::Any => true,
            Self::Tags(tags) => tags.iter().any(|t| t.strong_eq(current)),
        }
    }

    /// `If-None-Match` semantics: weak comparison.
    pub fn matches_weak(&self, current: &EntityTag) -> bool {
        match self {
            Self::Any => true,
            Self::Tags(tags) => tags.iter().any(|t| t.weak_eq(current)),
        }
    }
}

/// The header's condition; 400 when present but malformed.
fn condition(
    headers: &HeaderMap,
    name: &axum::http::HeaderName,
) -> Result<Option<Condition>, ApiError> {
    let Some(value) = headers.get(name) else {
        return Ok(None);
    };
    value
        .to_str()
        .ok()
        .and_then(Condition::parse)
        .map(Some)
        .ok_or_else(|| {
            ApiError::new(
                ErrorCode::InvalidRequest,
                format!("malformed {name} header"),
            )
        })
}

fn precondition_failed() -> ApiError {
    ApiError::new(
        ErrorCode::PreconditionFailed,
        "the resource has changed since the given ETag; fetch it again",
    )
}

/// The request's `If-Match`, for handlers that change a resource.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IfMatch(pub Option<Condition>);

impl IfMatch {
    /// Ok when no `If-Match` was sent or it matches `current`; 412 `precondition_failed`
    /// otherwise. Call it before applying the change, in the transaction that applies it.
    pub fn check(&self, current: &EntityTag) -> Result<(), ApiError> {
        match &self.0 {
            Some(condition) if !condition.matches_strong(current) => Err(precondition_failed()),
            _ => Ok(()),
        }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for IfMatch {
    type Rejection = ApiError;

    fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> impl Future<Output = Result<Self, ApiError>> + Send {
        std::future::ready(condition(&parts.headers, &IF_MATCH).map(Self))
    }
}

/// A response carrying an `ETag` header.
#[derive(Debug, Clone)]
pub struct Tagged<T>(pub EntityTag, pub T);

impl<T: IntoResponse> IntoResponse for Tagged<T> {
    fn into_response(self) -> Response {
        let mut response = self.1.into_response();
        response.headers_mut().insert(ETAG, self.0.header_value());
        response
    }
}

/// What a conditional read asks for.
struct ReadConditions {
    if_match: Option<Condition>,
    if_none_match: Option<Condition>,
}

impl ReadConditions {
    fn from_headers(headers: &HeaderMap) -> Result<Option<Self>, ApiError> {
        let if_match = condition(headers, &IF_MATCH)?;
        let if_none_match = condition(headers, &IF_NONE_MATCH)?;
        let any = if_match.is_some() || if_none_match.is_some();
        Ok(any.then_some(Self {
            if_match,
            if_none_match,
        }))
    }

    /// The status replacing a successful response tagged `current`, if any. `If-Match` is
    /// evaluated first (RFC 9110 section 13.2.2).
    fn outcome(&self, current: &EntityTag) -> Option<StatusCode> {
        if let Some(c) = &self.if_match
            && !c.matches_strong(current)
        {
            return Some(StatusCode::PRECONDITION_FAILED);
        }
        self.if_none_match
            .as_ref()
            .is_some_and(|c| c.matches_weak(current))
            .then_some(StatusCode::NOT_MODIFIED)
    }
}

/// Answers conditional `GET` and `HEAD` requests from the response's `ETag`.
pub async fn middleware(request: Request, next: Next) -> Response {
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        return next.run(request).await;
    }
    let conditions = match ReadConditions::from_headers(request.headers()) {
        Ok(Some(conditions)) => conditions,
        Ok(None) => return next.run(request).await,
        Err(error) => return error.into_response(),
    };
    let response = next.run(request).await;
    let current = response
        .headers()
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .and_then(EntityTag::parse);
    match current {
        Some(tag) if response.status().is_success() => match conditions.outcome(&tag) {
            Some(StatusCode::NOT_MODIFIED) => not_modified(response.headers()),
            Some(_) => precondition_failed().into_response(),
            None => response,
        },
        _ => response,
    }
}

/// 304 with the headers a 200 would have carried for caching (RFC 9110 section 15.4.5).
fn not_modified(original: &HeaderMap) -> Response {
    let mut response = StatusCode::NOT_MODIFIED.into_response();
    for name in [ETAG, CACHE_CONTROL, CONTENT_LOCATION, VARY] {
        if let Some(value) = original.get(&name) {
            response.headers_mut().insert(name, value.clone());
        }
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(s: &str) -> EntityTag {
        EntityTag::parse(s).unwrap()
    }

    #[test]
    fn revision_tags_are_strong_and_change_with_the_revision() {
        let id = Uuid::from_u128(7);
        let a = EntityTag::for_revision(id, 1);
        assert!(!a.is_weak());
        assert_ne!(a, EntityTag::for_revision(id, 2));
        assert_eq!(EntityTag::parse(&a.to_string()), Some(a));
    }

    #[test]
    fn parses_strong_weak_and_lists() {
        assert_eq!(tag("\"a\"").to_string(), "\"a\"");
        assert!(tag("W/\"a\"").is_weak());
        assert_eq!(
            Condition::parse(" \"a\" , W/\"b,c\",\"\"").unwrap(),
            Condition::Tags(vec![
                tag("\"a\""),
                tag("W/\"b,c\""),
                EntityTag::strong("").unwrap()
            ])
        );
        assert_eq!(Condition::parse("*"), Some(Condition::Any));
    }

    #[test]
    fn rejects_malformed_values() {
        for bad in ["a", "\"a", "\"a\" b", "w/\"a\"", "\"a\"\"b\"", "", " , "] {
            assert_eq!(Condition::parse(bad), None, "{bad:?}");
        }
        assert_eq!(EntityTag::parse("\"a\", \"b\""), None);
        assert_eq!(EntityTag::strong("has\"quote"), None);
    }

    #[test]
    fn non_ascii_tags_are_refused_so_every_tag_becomes_a_header() {
        assert_eq!(EntityTag::strong("caf\u{e9}"), None);
        assert_eq!(EntityTag::parse("\"caf\u{e9}\""), None);
        let tag = EntityTag::strong("v1~!").unwrap();
        assert_eq!(tag.header_value(), "\"v1~!\"");
    }

    #[test]
    fn if_match_uses_strong_and_if_none_match_weak_comparison() {
        let current = tag("\"v1\"");
        let weak = Condition::parse("W/\"v1\"").unwrap();
        assert!(!weak.matches_strong(&current));
        assert!(weak.matches_weak(&current));
        assert!(Condition::Any.matches_strong(&current));
    }

    #[test]
    fn if_match_check_fails_with_precondition_failed() {
        let current = tag("\"v2\"");
        assert!(IfMatch(None).check(&current).is_ok());
        assert!(IfMatch(Condition::parse("\"v2\"")).check(&current).is_ok());
        let err = IfMatch(Condition::parse("\"v1\""))
            .check(&current)
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::PreconditionFailed);
    }

    #[test]
    fn read_outcomes_follow_rfc_9110_precedence() {
        let current = tag("\"v2\"");
        let conditions = |m: Option<&str>, n: Option<&str>| ReadConditions {
            if_match: m.and_then(Condition::parse),
            if_none_match: n.and_then(Condition::parse),
        };
        let cases = [
            (
                conditions(None, Some("\"v2\"")),
                Some(StatusCode::NOT_MODIFIED),
            ),
            (conditions(None, Some("\"v1\"")), None),
            (
                conditions(Some("\"v1\""), Some("\"v2\"")),
                Some(StatusCode::PRECONDITION_FAILED),
            ),
            (
                conditions(Some("\"v2\""), Some("*")),
                Some(StatusCode::NOT_MODIFIED),
            ),
            (conditions(Some("\"v2\""), None), None),
        ];
        for (i, (c, expected)) in cases.into_iter().enumerate() {
            assert_eq!(c.outcome(&current), expected, "case {i}");
        }
    }

    #[test]
    fn tagged_sets_the_header() {
        let response = Tagged(tag("\"x\""), StatusCode::OK).into_response();
        assert_eq!(response.headers()[ETAG], "\"x\"");
    }
}
