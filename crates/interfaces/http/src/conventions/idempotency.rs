//! `Idempotency-Key` on JSON create requests (decision A14).
//!
//! A `POST` with a JSON body and an `Idempotency-Key` header is eligible; uploads
//! (`uploadType=…`), tus requests and every other method pass through as if the header were
//! absent. For an eligible request the middleware authenticates the caller (keys are scoped to
//! tenant and caller) and hashes method, path, query and body:
//!
//! - a stored response for the key with the same hash is replayed, without running the handler,
//!   and marked `Idempotent-Replayed: true`;
//! - a stored response with another hash answers 422 `idempotency_mismatch`;
//! - otherwise the handler runs, and a successful JSON response of at most 64 KiB is stored for
//!   `api.idempotency_ttl_hours`. Errors are not stored, so a failed request can be retried.
//!
//! Two requests with one key that arrive at the same moment can both run: the first to finish
//! stores its response, and later retries replay it.

use axum::body::{Body, Bytes};
use axum::extract::{FromRequestParts, Request, State};
use axum::http::header::CONTENT_TYPE;
use axum::http::request::Parts;
use axum::http::{HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use rustdrive_api_types::headers::IDEMPOTENCY_KEY;
use rustdrive_application::ports::idempotency_store::{
    IdempotencyKey, MAX_STORED_BODY, StoredResponse,
};
use rustdrive_application::{AppError, ErrorCode, Services};
use sha2::{Digest, Sha256};

use crate::auth::Authenticated;
use crate::error::ApiError;
use crate::state::AppState;

/// Response header set on a replayed response.
pub const REPLAYED_HEADER: &str = "idempotent-replayed";
/// Largest request body hashed (the JSON extractor's own limit).
const MAX_REQUEST_BODY: usize = 2 * 1024 * 1024;
/// Longest accepted key (the column allows 255).
const MAX_KEY_LEN: usize = 255;

/// Whether a request may be deduplicated: a JSON `POST` that is not an upload.
fn is_eligible(parts: &Parts) -> bool {
    parts.method == Method::POST
        && parts.headers.contains_key(IDEMPOTENCY_KEY)
        && is_json(parts.headers.get(CONTENT_TYPE))
        && !is_upload(parts.uri.path(), parts.uri.query())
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
    let Authenticated(ctx) = Authenticated::from_request_parts(&mut parts, state)
        .await
        .map_err(IntoResponse::into_response)?;
    let body = axum::body::to_bytes(body, MAX_REQUEST_BODY)
        .await
        .map_err(|_| too_large().into_response())?;
    let hash = request_hash(&parts, &body);
    let key = IdempotencyKey {
        tenant: ctx.tenant,
        actor: ctx.subject,
        key,
    };
    let services = &state.services;
    if let Some(stored) = lookup(services, &key).await.map_err(err_response)? {
        return replay(&stored, &hash).map_err(IntoResponse::into_response);
    }
    let response = next.run(Request::from_parts(parts, Body::from(body))).await;
    Ok(record(services, &key, hash, response).await)
}

fn too_large() -> ApiError {
    ApiError::new(ErrorCode::PayloadTooLarge, "the request body is too large")
}

fn err_response(err: AppError) -> Response {
    ApiError(err).into_response()
}

async fn lookup(
    services: &Services,
    key: &IdempotencyKey,
) -> Result<Option<StoredResponse>, AppError> {
    let now = services.clock.now();
    let mut tx = services.uow.begin().await?;
    let stored = tx.idempotency().get(key, now).await?;
    tx.rollback().await?;
    Ok(stored)
}

/// The stored response, or 422 when the key was used for another request.
fn replay(stored: &StoredResponse, hash: &[u8]) -> Result<Response, ApiError> {
    if stored.request_hash != hash {
        return Err(ApiError::new(
            ErrorCode::IdempotencyMismatch,
            "this Idempotency-Key was used with a different request",
        ));
    }
    let status = StatusCode::from_u16(stored.status).unwrap_or(StatusCode::OK);
    let content_type = HeaderValue::from_str(&stored.content_type)
        .unwrap_or(HeaderValue::from_static("application/json"));
    let mut response = (status, Bytes::from(stored.body.clone())).into_response();
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, content_type);
    headers.insert(REPLAYED_HEADER, HeaderValue::from_static("true"));
    Ok(response)
}

/// Stores a successful JSON response and returns it (rebuilt from its buffered body).
async fn record(
    services: &Services,
    key: &IdempotencyKey,
    request_hash: Vec<u8>,
    response: Response,
) -> Response {
    let storable = response.status().is_success() && is_json(response.headers().get(CONTENT_TYPE));
    if !storable {
        return response;
    }
    let (parts, body) = response.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, usize::MAX).await else {
        return err_response(AppError::internal("could not buffer the response body"));
    };
    if bytes.len() <= MAX_STORED_BODY {
        let now = services.clock.now();
        let stored = StoredResponse {
            request_hash,
            status: parts.status.as_u16(),
            content_type: content_type_of(&parts.headers),
            body: bytes.to_vec(),
            created_at: now,
            expires_at: now + services.settings.idempotency_ttl,
        };
        store(services, key, &stored).await;
    }
    Response::from_parts(parts, Body::from(bytes))
}

fn content_type_of(headers: &axum::http::HeaderMap) -> String {
    headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json")
        .to_owned()
}

/// Best effort: the effect already happened, so a failure to store is logged, not returned.
/// A `conflict` means a concurrent request with the same key stored its response first.
async fn store(services: &Services, key: &IdempotencyKey, stored: &StoredResponse) {
    let result = async {
        let mut tx = services.uow.begin().await?;
        tx.idempotency().put(key, stored).await?;
        tx.commit().await
    }
    .await;
    if let Err(err) = result {
        log_store_failure(&err);
    }
}

fn log_store_failure(err: &AppError) {
    tracing::warn!(code = %err.code(), error = ?err, "idempotent response not stored");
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
}
