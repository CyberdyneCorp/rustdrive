//! The site handler (task 5.3): host → slug → snapshot → path, then the file, a listing, a
//! redirect to a directory's trailing slash, or an error. The rules live in
//! `rustdrive_application::usecases::sites::serve`; this file maps HTTP to them.
//!
//! - Only `GET` and `HEAD`; anything else is 405. `HEAD` reads no blob storage.
//! - Files carry `ETag` (snapshot and path), `Cache-Control: public, max-age=60`,
//!   `Accept-Ranges`; `If-None-Match` is 304, a single `Range` 206 (416 with
//!   `Content-Range: bytes */size`), as on the download path.
//! - Errors are short plain-text answers with `Cache-Control: no-store`: 404, 410 for shredded
//!   content, 503 when the database or storage is unavailable (with `Retry-After` when the
//!   tenant's shard is down or the tenant is moving), 500 otherwise (logged).
//! - A segment that fails authentication ends the body stream, so the response is cut short.

use std::fmt::Write as _;
use std::io;

use axum::body::Body;
use axum::extract::State;
use axum::http::header::{
    ACCEPT_RANGES, ALLOW, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_SECURITY_POLICY,
    CONTENT_TYPE, ETAG, LOCATION, RETRY_AFTER,
};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use rustdrive_application::content::PlainStream;
use rustdrive_application::metrics::{Interface, count_download};
use rustdrive_application::usecases::sites::serve::{
    Listing, Resolved, Served, SiteFile, SiteServer,
};
use rustdrive_application::{AppError, ErrorCode};
use rustdrive_domain::SitePath;

use crate::SitesState;
use crate::host::{self, Target};
use crate::range;

/// Files: shared caches may keep them for a minute (a snapshot never changes; a republish
/// changes the `ETag`).
const FILE_CACHE: HeaderValue = HeaderValue::from_static("public, max-age=60");
const NO_STORE: HeaderValue = HeaderValue::from_static("no-store");
const HTML: HeaderValue = HeaderValue::from_static("text/html; charset=utf-8");

/// Every request that is not a health route.
pub async fn handle(
    State(state): State<SitesState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    if method != Method::GET && method != Method::HEAD {
        let mut response = plain(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
        response
            .headers_mut()
            .insert(ALLOW, HeaderValue::from_static("GET, HEAD"));
        return response;
    }
    let host = host::request_host(&uri, &headers);
    match host::classify(host, &state.domain) {
        Target::Site(slug) => site(&state, &slug, &method, &uri, &headers).await,
        Target::Apex => apex(),
        Target::Unknown => plain(StatusCode::NOT_FOUND, "not found"),
    }
}

async fn site(
    state: &SitesState,
    slug: &str,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
) -> Response {
    let shard_server = match state.sites.server(slug).await {
        Ok(Some(server)) => server,
        Ok(None) => return error(&AppError::not_found()),
        Err(err) => return error(&err),
    };
    let served = match shard_server.resolve(slug, uri.path()).await {
        Ok(served) => served,
        Err(err) => return error(&err),
    };
    let Served { site, resolved } = served;
    let mut response = match resolved {
        Resolved::File(file) => file_response(&shard_server, &file, method, headers).await,
        Resolved::Listing(listing) => listing_response(&listing, method),
        Resolved::Directory(path) => redirect(&path),
    };
    if let Some(csp) = site.csp.and_then(|c| HeaderValue::from_str(&c).ok()) {
        response.headers_mut().insert(CONTENT_SECURITY_POLICY, csp);
    }
    response
}

/// A file: 304, 200, 206 or 416.
async fn file_response(
    server: &SiteServer,
    file: &SiteFile,
    method: &Method,
    headers: &HeaderMap,
) -> Response {
    let tag = format!("\"{}\"", file.etag());
    if range::none_match(headers, &tag) {
        return not_modified(&tag);
    }
    let wanted = range::requested(headers, &tag);
    let opened = if method == Method::HEAD {
        file.select(wanted).map(|r| (r, Body::empty()))
    } else {
        server.open(file, wanted).await.map(|(r, body)| {
            (
                r,
                Body::from_stream(aborting(count_download(Interface::Sites, body))),
            )
        })
    };
    match opened {
        Ok((selected, body)) => {
            let partial = wanted.is_some();
            let mut response = (status(partial), body).into_response();
            let h = response.headers_mut();
            if partial {
                h.insert(CONTENT_RANGE, range::content_range(&selected, file.size()));
            }
            h.insert(
                CONTENT_LENGTH,
                HeaderValue::from(selected.end - selected.start),
            );
            h.insert(CONTENT_TYPE, media_type(&file.file.mime_type));
            file_headers(h, &tag);
            response
        }
        Err(err) if err.is(ErrorCode::RangeNotSatisfiable) => {
            let mut response = plain(StatusCode::RANGE_NOT_SATISFIABLE, "range not satisfiable");
            let h = response.headers_mut();
            h.insert(CONTENT_RANGE, range::unsatisfied(file.size()));
            h.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
            response
        }
        Err(err) => error(&err),
    }
}

fn status(partial: bool) -> StatusCode {
    if partial {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    }
}

fn file_headers(h: &mut HeaderMap, tag: &str) {
    if let Ok(value) = HeaderValue::from_str(tag) {
        h.insert(ETAG, value);
    }
    h.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(CACHE_CONTROL, FILE_CACHE);
}

fn not_modified(tag: &str) -> Response {
    let mut response = StatusCode::NOT_MODIFIED.into_response();
    file_headers(response.headers_mut(), tag);
    response.headers_mut().remove(ACCEPT_RANGES);
    response
}

/// Turns a failed segment into a body error, which aborts the response.
fn aborting(
    body: PlainStream,
) -> impl futures::Stream<Item = Result<axum::body::Bytes, io::Error>> {
    body.map(|chunk| {
        chunk.map_err(|err| {
            tracing::error!(code = %err.code(), error = ?err, "site file aborted");
            io::Error::other(err.code().as_str())
        })
    })
}

fn media_type(mime: &str) -> HeaderValue {
    HeaderValue::from_str(mime)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"))
}

/// 308 to the directory with its trailing slash. The location is built from the normalised
/// path, re-encoded, so it is always a path on this host (never `//other.host`).
fn redirect(path: &SitePath) -> Response {
    let mut location = String::from("/");
    for segment in path.as_str().split('/') {
        location.push_str(&encode(segment));
        location.push('/');
    }
    let mut response = StatusCode::PERMANENT_REDIRECT.into_response();
    let h = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(&location) {
        h.insert(LOCATION, value);
    }
    h.insert(CACHE_CONTROL, FILE_CACHE);
    response
}

/// A directory listing as HTML; names are escaped and links percent-encoded.
fn listing_response(listing: &Listing, method: &Method) -> Response {
    let title = escape(&listing.path.to_string());
    let mut html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Index of {title}</title></head><body><h1>Index of {title}</h1><ul>"
    );
    if !listing.path.is_root() {
        html.push_str("<li><a href=\"../\">../</a></li>");
    }
    for entry in &listing.entries {
        let slash = if entry.directory { "/" } else { "" };
        let _ = write!(
            html,
            "<li><a href=\"./{}{slash}\">{}{slash}</a></li>",
            encode(&entry.name),
            escape(&entry.name)
        );
    }
    html.push_str("</ul>");
    if listing.truncated {
        html.push_str(
            "<p><strong>This listing is incomplete:</strong> the directory holds more files than a listing shows.</p>",
        );
    }
    html.push_str("</body></html>");
    let len = html.len() as u64;
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(html)
    };
    let mut response = (StatusCode::OK, body).into_response();
    let h = response.headers_mut();
    h.insert(CONTENT_TYPE, HTML);
    h.insert(CONTENT_LENGTH, HeaderValue::from(len));
    h.insert(CACHE_CONTROL, FILE_CACHE);
    response
}

/// The apex of `sites.domain`: a fixed page.
fn apex() -> Response {
    let html = "<!doctype html><html><head><meta charset=\"utf-8\"><title>Rustdrive sites</title></head>\
                <body><p>Sites published with Rustdrive are served at their own subdomain.</p></body></html>";
    let mut response = (StatusCode::OK, html).into_response();
    let h = response.headers_mut();
    h.insert(CONTENT_TYPE, HTML);
    h.insert(CACHE_CONTROL, FILE_CACHE);
    response
}

fn error(err: &AppError) -> Response {
    match err.code() {
        ErrorCode::NotFound => plain(StatusCode::NOT_FOUND, "not found"),
        ErrorCode::ContentDestroyed => plain(StatusCode::GONE, "this content was destroyed"),
        ErrorCode::Unavailable | ErrorCode::ShardUnavailable | ErrorCode::TenantMoving => {
            unavailable(err)
        }
        _ => {
            tracing::error!(code = %err.code(), error = ?err, "site request failed");
            plain(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
        }
    }
}

/// 503, with the error's `Retry-After` when it has one (a shard down, a tenant moving).
fn unavailable(err: &AppError) -> Response {
    let mut response = plain(StatusCode::SERVICE_UNAVAILABLE, "temporarily unavailable");
    if let Some(after) = err.retry_after() {
        let seconds = HeaderValue::from(after.as_secs().max(1));
        response.headers_mut().insert(RETRY_AFTER, seconds);
    }
    response
}

fn plain(status: StatusCode, text: &'static str) -> Response {
    let mut response = (status, text).into_response();
    response.headers_mut().insert(CACHE_CONTROL, NO_STORE);
    response
}

/// Percent-encodes a path segment: unreserved characters stay.
fn encode(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// Escapes text for HTML content and attribute values.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_are_encoded_and_text_escaped() {
        assert_eq!(encode("a b/é"), "a%20b%2F%C3%A9");
        assert_eq!(encode("ok-._~"), "ok-._~");
        assert_eq!(
            escape("<a href='x'>&\""),
            "&lt;a href=&#39;x&#39;&gt;&amp;&quot;"
        );
    }

    #[test]
    fn shard_errors_are_503_with_retry_after() {
        for err in [AppError::shard_unavailable(), AppError::tenant_moving()] {
            let response = error(&err);
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(response.headers()[RETRY_AFTER], "5");
            assert_eq!(response.headers()[CACHE_CONTROL], "no-store");
        }
        let plain = error(&AppError::unavailable("storage"));
        assert_eq!(plain.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(plain.headers().get(RETRY_AFTER).is_none());
    }

    #[test]
    fn redirects_stay_on_the_host() {
        let path = SitePath::from_request("//evil.example/docs").unwrap();
        let response = redirect(&path);
        assert_eq!(response.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(response.headers()[LOCATION], "/evil.example/docs/");
    }
}
