//! Basic authentication only over TLS (task 3.1, decision C13 of D-4a.6).
//!
//! A request counts as TLS when a trusted proxy (`api.trusted_proxies`) forwards
//! `X-Forwarded-Proto: https`; with `dav.allow_insecure_http` (development) plain HTTP is
//! accepted too. W2-DAV adds the trusted-proxy check; until then nothing can prove a request
//! came over TLS, so every request is refused unless plain HTTP is allowed. It fails closed:
//! a forged `X-Forwarded-Proto` never gets a password over plain HTTP.

use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use crate::handler::DavSettings;

/// `403` for a request that did not come over TLS when plain HTTP is not allowed.
#[allow(
    clippy::result_large_err,
    reason = "the refusal is the response itself, built once per refused request"
)]
pub fn require_tls(settings: &DavSettings, _req: &Request) -> Result<(), Response> {
    if settings.allow_insecure_http {
        return Ok(());
    }
    Err((StatusCode::FORBIDDEN, "WebDAV requires HTTPS").into_response())
}
