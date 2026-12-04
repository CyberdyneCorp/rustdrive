//! Public file-request uploads (owned by W3-REQUESTS). No bearer token is required: the token in
//! the path is the credential ([`PublicToken`]), resolved locally, never through the `ReBAC`
//! graph. Uploaders never see the folder's contents.
//!
//! Unknown tokens answer 404; expired or closed requests 410 `link_gone`; requests that need
//! sign-in answer 401 without a session; uploads are rate limited per token and per client
//! (429 `rate_limited` with `Retry-After`) and refused with 413 or 415 past the request's
//! limits.

use axum::body::Body;
use rustdrive_api_types::file_requests::{PublicFileRequest, RequestUploadQuery, UploadReceipt};

use super::prelude::*;
use crate::auth::PublicToken;

/// What an uploader sees: the request's title, instructions and limits.
#[utoipa::path(
    get,
    path = "/v1/r/{token}",
    tag = "requests",
    operation_id = "openFileRequest",
    params(("token" = String, Path, description = "The request's token")),
    responses(
        (status = 200, description = "The request", body = PublicFileRequest),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
)]
pub(crate) async fn open_file_request(_token: PublicToken) -> ApiResult<Json<PublicFileRequest>> {
    Err(ApiError::not_implemented("file_requests.open"))
}

/// Upload one file to a request; the body is the file's bytes. The file lands in the
/// uploader's subfolder and is quarantined until scanned.
#[utoipa::path(
    post,
    path = "/v1/r/{token}/uploads",
    tag = "requests",
    operation_id = "uploadToFileRequest",
    params(("token" = String, Path, description = "The request's token"), RequestUploadQuery),
    request_body(content = Binary, content_type = "application/octet-stream"),
    responses(
        (status = 201, description = "The upload was received", body = UploadReceipt),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
)]
pub(crate) async fn upload_to_file_request(
    _token: PublicToken,
    ApiQuery(_query): ApiQuery<RequestUploadQuery>,
    _body: Body,
) -> ApiResult<(StatusCode, Json<UploadReceipt>)> {
    Err(ApiError::not_implemented("file_requests.upload"))
}
