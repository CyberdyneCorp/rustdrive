//! `Idempotency-Key` on JSON create requests (decision A14).
//!
//! A `POST` with a JSON body and an `Idempotency-Key` header is eligible; uploads
//! (`uploadType=…`), tus requests, AI insights and every other method pass through as if the
//! header were absent. For an eligible request the middleware authenticates the caller (keys are scoped to
//! tenant and caller; a read-only token is refused with 403 `insufficient_scope` before any
//! lookup), hashes method, path, query and body, and claims the key:
//!
//! - a finished response for the key with the same hash is replayed, with the headers listed in
//!   [`REPLAYED_HEADERS`], without running the handler, and marked `Idempotent-Replayed: true`;
//! - a key used with another hash answers 422 `idempotency_mismatch`;
//! - a key whose first request is still running answers 409 `conflict` with `Retry-After`;
//! - otherwise the key is reserved and the handler runs. A successful JSON response of at most
//!   64 KiB is stored for `api.idempotency_ttl_hours`; anything else releases the key, so a
//!   failed request can be retried.
//!
//! The handler runs in its own task, so its response is recorded even when the client hangs up
//! mid-request. A reservation whose request never finishes (the process died) lapses after
//! [`CLAIM_LEASE`].

use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{FromRequestParts, Request, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_LOCATION, CONTENT_TYPE, ETAG, LAST_MODIFIED, LOCATION, RETRY_AFTER,
};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use rustdrive_api_types::headers::IDEMPOTENCY_KEY;
use rustdrive_application::ports::idempotency_store::{
    Claim, ClaimRequest, IdempotencyKey, MAX_STORED_BODY, StoredResponse,
};
use rustdrive_application::{AppError, ErrorCode, RequestContext, Services};
use rustdrive_domain::Scope;
use sha2::{Digest, Sha256};
use tracing::Instrument;

use crate::auth::Authenticated;
use crate::error::ApiError;
use crate::state::AppState;

/// Response header set on a replayed response.
pub const REPLAYED_HEADER: &str = "idempotent-replayed";
/// Response headers stored and replayed along with status, `Content-Type` and body.
pub const REPLAYED_HEADERS: [HeaderName; 5] = [
    ETAG,
    LOCATION,
    CONTENT_LOCATION,
    CACHE_CONTROL,
    LAST_MODIFIED,
];
/// How long a reservation holds when its request never finishes.
pub const CLAIM_LEASE: Duration = Duration::from_mins(5);
/// Largest request body hashed (the JSON extractor's own limit).
const MAX_REQUEST_BODY: usize = 2 * 1024 * 1024;
/// Longest accepted key (the column allows 255).
const MAX_KEY_LEN: usize = 255;

/// Whether a request may be deduplicated: a JSON `POST` that is neither an upload nor a request
/// for insights.
fn is_eligible(parts: &Parts) -> bool {
    parts.method == Method::POST
        && parts.headers.contains_key(IDEMPOTENCY_KEY)
        && is_json(parts.headers.get(CONTENT_TYPE))
        && !is_upload(parts.uri.path(), parts.uri.query())
        && !is_insights(parts.uri.path())
}

fn is_json(content_type: Option<&HeaderValue>) -> bool {
    content_type
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|essence| essence.trim().eq_ignore_ascii_case("application/json"))
}

/// Simple uploads (`uploadType=…`, whose body may well be a JSON file) and tus.
fn is_upload(path: &str, query: Option<&str>) -> bool {
    let upload_type = query
        .unwrap_or("")
        .split('&')
        .any(|pair| pair.split('=').next() == Some("uploadType"));
    upload_type || path == "/v1/uploads" || path.starts_with("/v1/uploads/")
}

/// `POST /v1/files/{fileId}/insights`. Its answer is what a model read in an encrypted file: a
/// stored response would keep it in plain text, and replay it after a shred, a withdrawn consent
/// or a lost access. Asking twice queues one job, so nothing is lost.
fn is_insights(path: &str) -> bool {
    path.starts_with("/v1/files/") && path.trim_end_matches('/').ends_with("/insights")
}

/// The key header: 1 to 255 visible ASCII characters.
fn key_of(parts: &Parts) -> Result<String, ApiError> {
    parts
        .headers
        .get(IDEMPOTENCY_KEY)
        .and_then(|v| v.to_str().ok())
        .filter(|k| !k.is_empty() && k.len() <= MAX_KEY_LEN)
        .filter(|k| k.bytes().all(|b| b.is_ascii_graphic()))
        .map(str::to_owned)
        .ok_or_else(|| {
            ApiError::new(
                ErrorCode::InvalidRequest,
                "Idempotency-Key must be 1 to 255 visible ASCII characters",
            )
        })
}

/// The authenticated caller, who must hold a scope that can create (`write` or `admin`):
/// a read-only token neither creates nor replays.
async fn caller(parts: &mut Parts, state: &AppState) -> Result<RequestContext, ApiError> {
    let Authenticated(ctx) = Authenticated::from_request_parts(parts, state).await?;
    if !ctx.has_scope(Scope::Admin) {
        ctx.require_scope(Scope::Write)?;
    }
    Ok(ctx)
}

/// SHA-256 over length-prefixed method, path with query, and body.
fn request_hash(parts: &Parts, body: &[u8]) -> Vec<u8> {
    let target = parts
        .uri
        .path_and_query()
        .map_or(parts.uri.path(), |pq| pq.as_str());
    let mut hash = Sha256::new();
    for part in [parts.method.as_str().as_bytes(), target.as_bytes(), body] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    hash.finalize().to_vec()
}

/// Deduplicates eligible requests; see the module documentation.
pub async fn middleware(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let (parts, body) = request.into_parts();
    if !is_eligible(&parts) {
        return next.run(Request::from_parts(parts, body)).await;
    }
    match run(&state, parts, body, next).await {
        Ok(response) | Err(response) => response,
    }
}

async fn run(
    state: &AppState,
    mut parts: Parts,
    body: Body,
    next: Next,
) -> Result<Response, Response> {
    let key = key_of(&parts).map_err(IntoResponse::into_response)?;
    let ctx = caller(&mut parts, state)
        .await
        .map_err(IntoResponse::into_response)?;
    let body = axum::body::to_bytes(body, MAX_REQUEST_BODY)
        .await
        .map_err(|_| too_large().into_response())?;
    let hash = request_hash(&parts, &body);
    let services = state.services_for(&ctx).await.map_err(err_response)?;
    let key = IdempotencyKey {
        tenant: ctx.tenant,
        actor: ctx.subject,
        key,
    };
    match claim(&services, &key, &hash).await.map_err(err_response)? {
        Claim::Done(stored) => return replay(&stored, &hash).map_err(IntoResponse::into_response),
        Claim::InFlight { request_hash } => return Err(in_flight(&request_hash, &hash)),
        Claim::Acquired => {}
    }
    let request = Request::from_parts(parts, Body::from(body));
    let task = tokio::spawn(
        async move {
            let response = next.run(request).await;
            record(&services, &key, hash, response).await
        }
        .in_current_span(),
    );
    // A panicking handler leaves the reservation to lapse: whether its effect happened is
    // unknown, so the key must not be freed for an immediate retry.
    task.await
        .map_err(|_| err_response(AppError::internal("the request handler failed")))
}

fn too_large() -> ApiError {
    ApiError::new(ErrorCode::PayloadTooLarge, "the request body is too large")
}

fn err_response(err: AppError) -> Response {
    ApiError(err).into_response()
}

/// Reserves the key in a transaction of its own, so that concurrent requests see it.
async fn claim(
    services: &Services,
    key: &IdempotencyKey,
    request_hash: &[u8],
) -> Result<Claim, AppError> {
    let now = services.clock.now();
    let request = ClaimRequest {
        request_hash: request_hash.to_vec(),
        now,
        lease_expires_at: now + CLAIM_LEASE,
    };
    let mut tx = services.uow.begin().await?;
    let claim = tx.idempotency().claim(key, &request).await?;
    tx.commit().await?;
    Ok(claim)
}

/// The key's first request is still running: 422 for another request, 409 for a retry.
fn in_flight(stored_hash: &[u8], hash: &[u8]) -> Response {
    if stored_hash != hash {
        return mismatch().into_response();
    }
    let mut response = ApiError::new(
        ErrorCode::Conflict,
        "a request with this Idempotency-Key is still in progress",
    )
    .into_response();
    response
        .headers_mut()
        .insert(RETRY_AFTER, HeaderValue::from_static("1"));
    response
}

fn mismatch() -> ApiError {
    ApiError::new(
        ErrorCode::IdempotencyMismatch,
        "this Idempotency-Key was used with a different request",
    )
}

/// The stored response, or 422 when the key was used for another request.
fn replay(stored: &StoredResponse, hash: &[u8]) -> Result<Response, ApiError> {
    if stored.request_hash != hash {
        return Err(mismatch());
    }
    let status = StatusCode::from_u16(stored.status).unwrap_or(StatusCode::OK);
    let content_type = HeaderValue::from_str(&stored.content_type)
        .unwrap_or(HeaderValue::from_static("application/json"));
    let mut response = (status, Bytes::from(stored.body.clone())).into_response();
    let headers = response.headers_mut();
    for (name, value) in &stored.headers {
        let parsed = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        );
        if let (Ok(name), Ok(value)) = parsed {
            headers.append(name, value);
        }
    }
    headers.insert(CONTENT_TYPE, content_type);
    headers.insert(REPLAYED_HEADER, HeaderValue::from_static("true"));
    Ok(response)
}

/// Stores a successful JSON response of at most [`MAX_STORED_BODY`] and returns it (rebuilt
/// from its buffered body); releases the key for anything else.
async fn record(
    services: &Services,
    key: &IdempotencyKey,
    request_hash: Vec<u8>,
    response: Response,
) -> Response {
    let storable = response.status().is_success() && is_json(response.headers().get(CONTENT_TYPE));
    if !storable {
        release(services, key, &request_hash).await;
        return response;
    }
    let (parts, body) = response.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, usize::MAX).await else {
        release(services, key, &request_hash).await;
        return err_response(AppError::internal("could not buffer the response body"));
    };
    if bytes.len() > MAX_STORED_BODY {
        release(services, key, &request_hash).await;
    } else {
        let now = services.clock.now();
        let stored = StoredResponse {
            request_hash,
            status: parts.status.as_u16(),
            content_type: content_type_of(&parts.headers),
            headers: replayed_headers(&parts.headers),
            body: bytes.to_vec(),
            created_at: now,
            expires_at: now + services.settings.idempotency_ttl,
        };
        complete(services, key, &stored).await;
    }
    Response::from_parts(parts, Body::from(bytes))
}

fn content_type_of(headers: &HeaderMap) -> String {
    headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json")
        .to_owned()
}

/// The [`REPLAYED_HEADERS`] of a response, in order.
fn replayed_headers(headers: &HeaderMap) -> Vec<(String, String)> {
    REPLAYED_HEADERS
        .iter()
        .flat_map(|name| {
            headers
                .get_all(name)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .map(|v| (name.as_str().to_owned(), v.to_owned()))
        })
        .collect()
}

/// Best effort: the effect already happened, so a failure to store is logged, not returned.
/// The reservation then lapses after [`CLAIM_LEASE`].
async fn complete(services: &Services, key: &IdempotencyKey, stored: &StoredResponse) {
    let result = async {
        let mut tx = services.uow.begin().await?;
        tx.idempotency().complete(key, stored).await?;
        tx.commit().await
    }
    .await;
    if let Err(err) = result {
        log_failure("idempotent response not stored", &err);
    }
}

/// Best effort as well: an unreleased reservation lapses after [`CLAIM_LEASE`].
async fn release(services: &Services, key: &IdempotencyKey, request_hash: &[u8]) {
    let result = async {
        let mut tx = services.uow.begin().await?;
        tx.idempotency().release(key, request_hash).await?;
        tx.commit().await
    }
    .await;
    if let Err(err) = result {
        log_failure("idempotency key not released", &err);
    }
}

fn log_failure(message: &str, err: &AppError) {
    tracing::warn!(code = %err.code(), error = ?err, "{message}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Request as HttpRequest;

    fn parts(method: Method, uri: &str, content_type: Option<&str>, key: Option<&str>) -> Parts {
        let mut builder = HttpRequest::builder().method(method).uri(uri);
        if let Some(ct) = content_type {
            builder = builder.header(CONTENT_TYPE, ct);
        }
        if let Some(k) = key {
            builder = builder.header(IDEMPOTENCY_KEY, k);
        }
        builder.body(()).unwrap().into_parts().0
    }

    #[test]
    fn only_json_posts_with_a_key_that_are_not_uploads_are_eligible() {
        let json = Some("application/json; charset=utf-8");
        let key = Some("k1");
        assert!(is_eligible(&parts(Method::POST, "/v1/files", json, key)));
        assert!(is_eligible(&parts(Method::POST, "/v1/drives", json, key)));
        let ineligible = [
            parts(Method::POST, "/v1/files", json, None),
            parts(Method::PATCH, "/v1/files/x", json, key),
            parts(Method::POST, "/v1/files?uploadType=media", json, key),
            parts(Method::POST, "/v1/files", Some("application/pdf"), key),
            parts(Method::POST, "/v1/uploads", json, key),
            parts(Method::POST, "/v1/uploads/abc", json, key),
            parts(Method::POST, "/v1/files/x/insights", json, key),
        ];
        for p in ineligible {
            assert!(!is_eligible(&p), "{} {}", p.method, p.uri);
        }
    }

    #[test]
    fn keys_must_be_short_visible_ascii() {
        let ok = parts(Method::POST, "/", None, Some("abc-123_X"));
        assert_eq!(key_of(&ok).unwrap(), "abc-123_X");
        let long = "a".repeat(256);
        for bad in ["", "a b", long.as_str()] {
            let p = parts(Method::POST, "/", None, Some(bad));
            assert_eq!(key_of(&p).unwrap_err().code(), ErrorCode::InvalidRequest);
        }
    }

    #[test]
    fn the_hash_covers_method_target_and_body() {
        let a = parts(Method::POST, "/v1/files", None, None);
        let b = parts(Method::POST, "/v1/files?x=1", None, None);
        let base = request_hash(&a, b"{}");
        assert_eq!(base, request_hash(&a, b"{}"));
        assert_ne!(base, request_hash(&b, b"{}"));
        assert_ne!(base, request_hash(&a, b"{ }"));
    }

    #[test]
    fn only_listed_headers_are_kept_for_replay() {
        let mut headers = HeaderMap::new();
        headers.insert(ETAG, HeaderValue::from_static("\"t\""));
        headers.insert(LOCATION, HeaderValue::from_static("/v1/files/1"));
        headers.insert("x-request-id", HeaderValue::from_static("r1"));
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        assert_eq!(
            replayed_headers(&headers),
            vec![
                ("etag".to_owned(), "\"t\"".to_owned()),
                ("location".to_owned(), "/v1/files/1".to_owned()),
            ]
        );
    }
}
