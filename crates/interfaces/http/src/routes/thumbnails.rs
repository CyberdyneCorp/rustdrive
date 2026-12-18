//! `GET /v1/files/{fileId}/thumbnail` (change `thumbnails-previews`, TH9), and the answers the
//! share-link route (`GET /v1/s/{token}/thumbnail`, TH10, in [`super::share_public`]) shares
//! with it. The rules live in `rustdrive_application::usecases::thumbnails`.
//!
//! - **200**: the picture, `image/jpeg`, `nosniff`. Signed in: `private, no-cache` and an
//!   `ETag` made of the version and the size, never of the stored content, so two files with
//!   the same content get different tags. Through a link: `no-store` and no tag.
//! - **202** with `Retry-After: 1` and `no-store`: a job makes it; ask again.
//! - **304**: `If-None-Match` names the current tag. Access is checked first, so a revoked
//!   caller gets 404, never 304, and blob storage is not read.

use axum::body::{Body, Bytes};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, ETAG, RETRY_AFTER, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};

use rustdrive_application::Services;
use rustdrive_application::usecases::thumbnails::{self as uc, ThumbnailAnswer, ThumbnailContent};
use rustdrive_domain::NodeId;

use super::content::{is_not_modified, not_modified};
use super::prelude::*;
use crate::conventions::EntityTag;

/// Seconds a client waits before asking again for a picture being made.
const RETRY_AFTER_SECONDS: HeaderValue = HeaderValue::from_static("1");
/// Signed in: browsers keep a copy but revalidate it on each use; shared caches store none.
const PRIVATE: HeaderValue = HeaderValue::from_static("private, no-cache");
/// Through a link, and while pending: nobody stores it.
pub(crate) const NO_STORE: HeaderValue = HeaderValue::from_static("no-store");

/// Get a file's thumbnail: a JPEG of its current version, at most 512 pixels on the longer
/// side, upright and without the original's metadata.
///
/// Needs read access, like a download: 404 without it, 410 `content_destroyed` after a shred.
/// The first request queues the job that makes it and answers 202 with `Retry-After`; ask
/// again then. A file without a thumbnail (`hasThumbnail` false, a picture the decoder
/// refused, or thumbnails turned off) answers 404 `no_thumbnail`. Send the `ETag` in
/// `If-None-Match` to get 304 while the picture is unchanged.
#[utoipa::path(
    get,
    path = "/v1/files/{fileId}/thumbnail",
    tag = "files",
    operation_id = "getFileThumbnail",
    params(("fileId" = Uuid, Path)),
    responses(
        (status = 200, description = "The thumbnail", body = Binary, content_type = "image/jpeg"),
        (status = 202, description = "Being made: ask again after `Retry-After` seconds",
            headers(("Retry-After" = u32, description = "Seconds to wait"))),
        (status = 304, description = "Not modified"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn file_thumbnail(
    RequireScope { ctx, services, .. }: RequireScope<Read>,
    ApiPath(id): ApiPath<Uuid>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let content = match uc::request_thumbnail(&services, &ctx, NodeId::from_uuid(id)).await? {
        ThumbnailAnswer::Ready(content) => content,
        ThumbnailAnswer::Pending => return Ok(pending()),
    };
    let tag = thumbnail_tag(&content);
    if is_not_modified(&headers, &tag) {
        return Ok(not_modified(tag));
    }
    let bytes = uc::read_thumbnail(&services, &content).await?;
    let mut response = picture(bytes, PRIVATE);
    response.headers_mut().insert(ETAG, tag.header_value());
    Ok(response)
}

/// The answer to `answer` through a share link: the picture with `no-store`, or 202.
pub(crate) async fn link_answer(s: &Services, answer: ThumbnailAnswer) -> ApiResult<Response> {
    match answer {
        ThumbnailAnswer::Ready(content) => {
            let bytes = uc::read_thumbnail(s, &content).await?;
            Ok(picture(bytes, NO_STORE))
        }
        ThumbnailAnswer::Pending => Ok(pending()),
    }
}

/// The picture's `ETag`: its version and size, which change with the picture and only with it.
fn thumbnail_tag(content: &ThumbnailContent) -> EntityTag {
    let version = content.version.as_uuid().simple();
    EntityTag::strong(format!("{version}-t{}", content.size.get()))
        .unwrap_or_else(|| unreachable!("a UUID and a number make a valid tag"))
}

/// 202: being made.
fn pending() -> Response {
    let mut response = StatusCode::ACCEPTED.into_response();
    let headers = response.headers_mut();
    headers.insert(RETRY_AFTER, RETRY_AFTER_SECONDS);
    headers.insert(CACHE_CONTROL, NO_STORE);
    response
}

/// 200 with the picture, cached as `cache` says.
fn picture(bytes: Bytes, cache: HeaderValue) -> Response {
    let len = bytes.len();
    let mut response = (StatusCode::OK, Body::from(bytes)).into_response();
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
    headers.insert(CONTENT_LENGTH, HeaderValue::from(len));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(CACHE_CONTROL, cache);
    response
}
