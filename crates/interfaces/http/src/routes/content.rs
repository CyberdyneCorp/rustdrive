//! Streamed, decrypted downloads (owned by W3-DOWNLOAD). The rules live in
//! `rustdrive_application::usecases::download`; this file maps HTTP to them.
//!
//! - The `ETag` names the version, so it changes with the content and only with it.
//! - `If-None-Match` is answered (304) before blob storage is touched; `If-Match` is left to
//!   the conditional-request middleware.
//! - `Range` and `If-Range` select a single range (see [`crate::range`]); 416 carries
//!   `Content-Range: bytes */size`.
//! - The body is streamed with its `Content-Length`. A segment that fails authentication ends
//!   the stream with an error, so the connection is cut short and the client never sees a
//!   complete response; the failure is logged.
//! - `HEAD` answers the same headers from metadata alone: blob storage is not read.

use std::io;

use axum::body::Body;
use axum::extract::State;
use axum::http::header::{
    ACCEPT_RANGES, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE,
    ETAG, IF_MATCH, IF_NONE_MATCH, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderValue, Method};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use rustdrive_api_types::files::ContentQuery;
use rustdrive_application::ErrorCode;
use rustdrive_application::content::PlainStream;
pub(crate) use rustdrive_application::metrics::Interface;
use rustdrive_application::metrics::count_download;
use rustdrive_application::usecases::download::{self as uc, FileContent, Selection};
use rustdrive_domain::{NodeId, Version, VersionId};

use super::prelude::*;
use crate::conventions::EntityTag;
use crate::conventions::etag::Condition;
use crate::range;
use crate::state::AppState;

/// Download a file's content (or an older version's with `versionId`).
///
/// Supports `Range` (one range; 206 or 416), `ETag`, `If-None-Match` and `If-Range`. Content
/// whose key was destroyed answers 410 `content_destroyed`.
#[utoipa::path(
    get,
    path = "/v1/files/{fileId}/content",
    tag = "files",
    operation_id = "downloadFile",
    params(("fileId" = Uuid, Path), ContentQuery),
    responses(
        (status = 200, description = "The whole content", body = Binary, content_type = "application/octet-stream"),
        (status = 206, description = "The requested range", body = Binary, content_type = "application/octet-stream"),
        (status = 304, description = "Not modified"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn download(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<ContentQuery>,
    method: Method,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let s = &app.services;
    let version = query.version_id.map(VersionId::from_uuid);
    let content = uc::locate(s, &ctx, NodeId::from_uuid(id), version).await?;
    let tag = version_tag(&content.version);
    if is_not_modified(&headers, &tag) {
        return Ok(not_modified(tag));
    }
    let wanted = range::requested(&headers, &tag);
    let selected = if method == Method::HEAD {
        uc::select(&content, wanted).map(|selection| (selection, Body::empty()))
    } else {
        uc::open(s, &content, wanted).await.map(|opened| {
            (
                opened.selection,
                Body::from_stream(counted(Interface::Api, opened.body)),
            )
        })
    };
    match selected {
        Ok((selection, body)) => Ok(respond(&content, &selection, body, &tag)),
        Err(err) if err.code() == ErrorCode::RangeNotSatisfiable => {
            Ok(range_not_satisfiable(err, content.size()))
        }
        Err(err) => Err(err.into()),
    }
}

/// Sent with every 200, 206 and 304: browsers may keep a copy but must revalidate it, and
/// shared caches must not store it.
const CACHE_POLICY: HeaderValue = HeaderValue::from_static("private, no-cache");

/// The content's `ETag`: the version ID, which changes with every new content.
pub(crate) fn version_tag(version: &Version) -> EntityTag {
    EntityTag::strong(version.id.as_uuid().simple().to_string())
        .unwrap_or_else(|| unreachable!("a UUID is a valid tag"))
}

/// `If-None-Match` matches and no `If-Match` needs the middleware's precedence.
fn is_not_modified(headers: &HeaderMap, current: &EntityTag) -> bool {
    !headers.contains_key(IF_MATCH)
        && headers
            .get(IF_NONE_MATCH)
            .and_then(|v| v.to_str().ok())
            .and_then(Condition::parse)
            .is_some_and(|c| c.matches_weak(current))
}

fn not_modified(tag: EntityTag) -> Response {
    let mut response = StatusCode::NOT_MODIFIED.into_response();
    let headers = response.headers_mut();
    headers.insert(ETAG, tag.header_value());
    headers.insert(CACHE_CONTROL, CACHE_POLICY);
    response
}

fn range_not_satisfiable(err: rustdrive_application::AppError, size: u64) -> Response {
    let mut response = ApiError::from(err).into_response();
    let headers = response.headers_mut();
    headers.insert(CONTENT_RANGE, range::unsatisfied(size));
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    response
}

/// A 200 or 206 for `selection` with `body` (empty for `HEAD`).
pub(crate) fn respond(
    content: &FileContent,
    selection: &Selection,
    body: Body,
    tag: &EntityTag,
) -> Response {
    let status = if selection.partial {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    let len = selection.range.end - selection.range.start;
    let mut response = (status, body).into_response();
    let headers = response.headers_mut();
    if selection.partial {
        headers.insert(
            CONTENT_RANGE,
            range::content_range(&selection.range, selection.size),
        );
    }
    headers.insert(CONTENT_LENGTH, HeaderValue::from(len));
    headers.insert(CONTENT_TYPE, media_type(&content.version.mime_type));
    headers.insert(CONTENT_DISPOSITION, disposition(content.node.name.as_str()));
    headers.insert(ETAG, tag.header_value());
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(CACHE_CONTROL, CACHE_POLICY);
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

/// Counts sent bytes for the download metric of `interface` and turns a failure into a body
/// error, which aborts the response.
pub(crate) fn counted(
    interface: Interface,
    body: PlainStream,
) -> impl futures::Stream<Item = Result<axum::body::Bytes, io::Error>> {
    count_download(interface, body).map(|chunk| match chunk {
        Ok(bytes) => Ok(bytes),
        Err(err) => {
            tracing::error!(code = %err.code(), error = ?err, "download aborted");
            Err(io::Error::other(err.code().as_str()))
        }
    })
}

fn media_type(mime: &str) -> HeaderValue {
    HeaderValue::from_str(mime)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"))
}

/// `attachment` with the file name in RFC 8187 encoding, so content is saved, never rendered
/// in the API's origin.
fn disposition(name: &str) -> HeaderValue {
    use std::fmt::Write as _;
    let mut value = String::from("attachment; filename*=UTF-8''");
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte) {
            value.push(char::from(byte));
        } else {
            let _ = write!(value, "%{byte:02X}");
        }
    }
    HeaderValue::from_str(&value).unwrap_or_else(|_| HeaderValue::from_static("attachment"))
}
