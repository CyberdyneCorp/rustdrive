//! Cross-origin access for the web app when it is served from another origin than the API
//! (`api.cors_allowed_origins`). Off by default: with no origins configured, no CORS headers
//! are sent and browsers keep the same-origin rule.
//!
//! Requests carry a bearer token, never cookies, so credentials are not allowed. Only the listed
//! origins are echoed; there is no wildcard.
//!
//! tower-http's `CorsLayer` answers every `OPTIONS` request as a preflight, without calling the
//! router. `OPTIONS /v1/uploads` is also the tus capabilities request (`Rustdrive-Chunk-Multiple`,
//! `Tus-Max-Size`), so [`Cors`] hands only real preflights (`Origin` and
//! `Access-Control-Request-Method` both present) to it. Any other `OPTIONS` reaches the router,
//! and a listed origin gets the same response headers as on any other request.

use std::task::{Context, Poll};
use std::time::Duration;

use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Response, header};
use futures::future::{BoxFuture, Either, FutureExt};
use tower::{Layer, Service};
use tower_http::cors::{self, AllowOrigin, CorsLayer};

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
pub fn layer(origins: &[Origin]) -> Option<Cors> {
    if origins.is_empty() {
        return None;
    }
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::list(origins.iter().cloned()))
        .allow_methods(METHODS)
        .allow_headers(ALLOWED_HEADERS.map(HeaderName::from_static))
        .expose_headers(EXPOSED_HEADERS.map(HeaderName::from_static))
        .max_age(PREFLIGHT_MAX_AGE);
    Some(Cors {
        cors,
        origins: origins.to_vec(),
    })
}

/// [`CorsLayer`] for preflights and cross-origin requests; other `OPTIONS` requests reach the
/// router (see the module comment).
#[derive(Debug, Clone)]
pub struct Cors {
    cors: CorsLayer,
    origins: Vec<Origin>,
}

impl<S: Clone> Layer<S> for Cors {
    type Service = CorsService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        CorsService {
            cors: self.cors.layer(inner.clone()),
            inner,
            origins: self.origins.clone(),
        }
    }
}

/// The service [`Cors`] wraps around the router.
#[derive(Debug, Clone)]
pub struct CorsService<S> {
    cors: cors::Cors<S>,
    inner: S,
    origins: Vec<Origin>,
}

/// Whether `req` is a CORS preflight: `OPTIONS` with `Origin` and `Access-Control-Request-Method`.
fn is_preflight<B>(req: &Request<B>) -> bool {
    req.method() == Method::OPTIONS
        && req.headers().contains_key(header::ORIGIN)
        && req
            .headers()
            .contains_key(header::ACCESS_CONTROL_REQUEST_METHOD)
}

/// The headers tower-http adds to a non-preflight response for a listed `origin`.
fn response_headers(origin: &Origin) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin.clone());
    let exposed = HeaderValue::from_str(&EXPOSED_HEADERS.join(","))
        .expect("the exposed header names are valid header characters");
    headers.insert(header::ACCESS_CONTROL_EXPOSE_HEADERS, exposed);
    headers.append(header::VARY, HeaderValue::from_static("origin"));
    headers.append(
        header::VARY,
        HeaderValue::from_static("access-control-request-method"),
    );
    headers.append(
        header::VARY,
        HeaderValue::from_static("access-control-request-headers"),
    );
    headers
}

impl<S, ReqBody, ResBody> Service<Request<ReqBody>> for CorsService<S>
where
    S: Service<Request<ReqBody>, Response = Response<ResBody>> + Clone + Send + 'static,
    S::Future: Send + 'static,
    ResBody: Default + Send + 'static,
{
    type Response = Response<ResBody>;
    type Error = S::Error;
    type Future = Either<
        cors::ResponseFuture<S::Future>,
        BoxFuture<'static, Result<Response<ResBody>, S::Error>>,
    >;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        // Both wrap clones of one router, which is always ready.
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request<ReqBody>) -> Self::Future {
        if req.method() != Method::OPTIONS || is_preflight(&req) {
            return Either::Left(self.cors.call(req));
        }
        let origin = req
            .headers()
            .get(header::ORIGIN)
            .filter(|o| self.origins.contains(o))
            .cloned();
        let response = self.inner.call(req);
        Either::Right(
            async move {
                let mut response = response.await?;
                if let Some(origin) = origin {
                    response.headers_mut().extend(response_headers(&origin));
                }
                Ok(response)
            }
            .boxed(),
        )
    }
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
