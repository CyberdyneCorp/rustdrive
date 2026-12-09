//! Cross-origin access for the web app when it is served from another origin than the API
//! (`api.cors_allowed_origins`). Off by default: with no origins configured, no CORS headers
//! are sent and browsers keep the same-origin rule.
//!
//! Requests carry a bearer token, never cookies, so credentials are not allowed. Only the listed
//! origins are echoed; there is no wildcard.

use std::time::Duration;

use axum::http::{HeaderName, HeaderValue, Method};
use tower_http::cors::{AllowOrigin, CorsLayer};

/// A configured origin, as browsers send it in `Origin`.
pub type Origin = HeaderValue;

/// How long a browser may cache a preflight answer.
const PREFLIGHT_MAX_AGE: Duration = Duration::from_mins(10);

/// Request headers the web app sends: auth, conventions, ranges, tus, link passwords, the
/// change stream's `Last-Event-ID` and the consistency token.
const ALLOWED_HEADERS: [&str; 18] = [
    "authorization",
    "content-type",
    "idempotency-key",
    "if-match",
    "if-none-match",
    "if-range",
    "last-event-id",
    "range",
    "rustdrive-link-password",
    "tus-resumable",
    "upload-concat",
    "upload-defer-length",
    "upload-length",
    "upload-metadata",
    "upload-offset",
    "x-request-id",
    "x-rustdrive-consistency",
    "x-rustdrive-tenant",
];

/// Response headers the web app reads besides the CORS-safelisted ones.
const EXPOSED_HEADERS: [&str; 16] = [
    "content-disposition",
    "content-range",
    "etag",
    "location",
    "retry-after",
    "rustdrive-chunk-multiple",
    "rustdrive-file-id",
    "tus-extension",
    "tus-max-size",
    "tus-resumable",
    "tus-version",
    "upload-expires",
    "upload-length",
    "upload-offset",
    "x-request-id",
    "x-rustdrive-consistency",
];

const METHODS: [Method; 7] = [
    Method::GET,
    Method::HEAD,
    Method::POST,
    Method::PUT,
    Method::PATCH,
    Method::DELETE,
    Method::OPTIONS,
];

/// The CORS layer for `origins`, or `None` when none are configured.
pub fn layer(origins: &[Origin]) -> Option<CorsLayer> {
    if origins.is_empty() {
        return None;
    }
    Some(
        CorsLayer::new()
            .allow_origin(AllowOrigin::list(origins.iter().cloned()))
            .allow_methods(METHODS)
            .allow_headers(ALLOWED_HEADERS.map(HeaderName::from_static))
            .expose_headers(EXPOSED_HEADERS.map(HeaderName::from_static))
            .max_age(PREFLIGHT_MAX_AGE),
    )
}

/// Parses a configured origin: `http` or `https`, a host, an optional port, and nothing else
/// (no path, no trailing slash, no wildcard), as browsers send it in `Origin`.
pub fn parse_origin(origin: &str) -> Result<Origin, String> {
    let rest = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
        .ok_or_else(|| format!("CORS origin `{origin}` must start with http:// or https://"))?;
    let valid_host = !rest.is_empty()
        && rest
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'));
    if !valid_host {
        return Err(format!(
            "CORS origin `{origin}` must be scheme://host[:port] with no path or wildcard"
        ));
    }
    HeaderValue::from_str(origin).map_err(|_| format!("CORS origin `{origin}` is not valid"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins_are_scheme_host_and_port_only() {
        for good in [
            "http://127.0.0.1:28080",
            "https://drive.example.com",
            "http://[::1]:5173",
        ] {
            assert!(parse_origin(good).is_ok(), "{good}");
        }
        for bad in [
            "*",
            "drive.example.com",
            "https://drive.example.com/",
            "https://drive.example.com/app",
            "https://*.example.com",
            "ftp://drive.example.com",
            "https://",
        ] {
            assert!(parse_origin(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn no_origins_means_no_layer() {
        assert!(layer(&[]).is_none());
    }
}
