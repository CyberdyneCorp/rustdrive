//! Resumable uploads, tus 1.0 with the creation and termination extensions (owned by
//! W3-UPLOAD). The rules live in `rustdrive_application::usecases::upload`; this file maps the
//! tus headers to them.
//!
//! Every chunk but the last must be a multiple of 5 MiB (decision A7, advertised in the
//! `Rustdrive-Chunk-Multiple` header of `OPTIONS`). Upload state is in the database, so any
//! node can take the next chunk.

use axum::body::Body;
use axum::extract::State;
use axum::http::header::{CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, LOCATION};
use axum::http::{HeaderMap, HeaderName, HeaderValue};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rustdrive_api_types::headers::{self, tus};
use rustdrive_application::ErrorCode;
use rustdrive_application::usecases::upload::{self as uc, Chunk, CreateUpload, Progress};
use rustdrive_domain::{CHUNK_MULTIPLE, NodeId, UploadId};

use super::files_upload::{Interface, counted, mime_type};
use super::prelude::*;
use crate::state::AppState;

/// Discover the tus protocol version, extensions, size limit and chunk multiple.
#[utoipa::path(
    options,
    path = "/v1/uploads",
    tag = "uploads",
    operation_id = "uploadOptions",
    responses(
        (status = 204, description = "tus capabilities in `Tus-*` headers"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
)]
pub(crate) async fn options_uploads(State(app): State<AppState>) -> Response {
    let max = app.services.settings.upload_max_bytes;
    tus_response(StatusCode::NO_CONTENT, |h| {
        h.insert(
            name(tus::VERSION),
            HeaderValue::from_static(tus::PROTOCOL_VERSION),
        );
        h.insert(
            name(tus::EXTENSION),
            HeaderValue::from_static(tus::EXTENSIONS),
        );
        h.insert(name(tus::MAX_SIZE), HeaderValue::from(max));
        h.insert(
            name(headers::CHUNK_MULTIPLE),
            HeaderValue::from(CHUNK_MULTIPLE),
        );
    })
}

/// Start an upload (`Upload-Length`, `Upload-Metadata` with `parentId` and `name`, or
/// `fileId`, and optionally `mimeType`). Answers 201 with `Location`.
#[utoipa::path(
    post,
    path = "/v1/uploads",
    tag = "uploads",
    operation_id = "createUpload",
    responses(
        (status = 201, description = "Created; `Location` names the upload"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn create_upload(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    headers: HeaderMap,
) -> Response {
    let created = async {
        check_version(&headers)?;
        let length = number(&headers, tus::UPLOAD_LENGTH)?;
        let metadata = Metadata::parse(headers.get(tus::UPLOAD_METADATA))?;
        let cmd = CreateUpload {
            target: uc::target_from(metadata.parent, metadata.name, metadata.file)?,
            length,
            mime_type: metadata.mime_type,
        };
        Ok::<_, ApiError>(uc::create_upload(&app.services, &ctx, cmd).await?)
    };
    match created.await {
        Ok(progress) => tus_response(StatusCode::CREATED, |h| {
            let location = format!("/v1/uploads/{}", progress.id.as_uuid());
            if let Ok(location) = HeaderValue::try_from(location) {
                h.insert(LOCATION, location);
            }
            progress_headers(h, &progress);
        }),
        Err(err) => tus_error(err),
    }
}

/// The stored offset (`Upload-Offset`), to resume after an interruption. Once the upload is
/// committed, `Rustdrive-File-Id` names the file.
#[utoipa::path(
    head,
    path = "/v1/uploads/{uploadId}",
    tag = "uploads",
    operation_id = "uploadOffset",
    params(("uploadId" = Uuid, Path)),
    responses(
        (status = 200, description = "`Upload-Offset` and `Upload-Length` headers"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn upload_offset(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath(id): ApiPath<Uuid>,
    headers: HeaderMap,
) -> Response {
    let progress = async {
        check_version(&headers)?;
        Ok::<_, ApiError>(uc::upload_progress(&app.services, &ctx, UploadId::from_uuid(id)).await?)
    };
    match progress.await {
        Ok(progress) => tus_response(StatusCode::OK, |h| {
            h.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            progress_headers(h, &progress);
        }),
        Err(err) => tus_error(err),
    }
}

/// Append a chunk at `Upload-Offset` (409 `offset_mismatch` if it differs). The final chunk
/// commits the file and returns `Rustdrive-File-Id`.
#[utoipa::path(
    patch,
    path = "/v1/uploads/{uploadId}",
    tag = "uploads",
    operation_id = "appendChunk",
    params(("uploadId" = Uuid, Path)),
    request_body(content = Binary, content_type = "application/offset+octet-stream"),
    responses(
        (status = 204, description = "Stored; the new `Upload-Offset` is in the headers"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn append_chunk(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath(id): ApiPath<Uuid>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let stored = async {
        check_version(&headers)?;
        check_chunk_type(&headers)?;
        let chunk = Chunk {
            upload: UploadId::from_uuid(id),
            offset: number(&headers, tus::UPLOAD_OFFSET)?,
            len: number(&headers, CONTENT_LENGTH.as_str())?,
            body: counted(Interface::Api, body),
        };
        Ok::<_, ApiError>(uc::append_chunk(&app.services, &ctx, chunk).await?)
    };
    match stored.await {
        Ok(progress) => tus_response(StatusCode::NO_CONTENT, |h| progress_headers(h, &progress)),
        Err(err) => tus_error(err),
    }
}

/// Abort an upload and discard what was staged.
#[utoipa::path(
    delete,
    path = "/v1/uploads/{uploadId}",
    tag = "uploads",
    operation_id = "terminateUpload",
    params(("uploadId" = Uuid, Path)),
    responses(
        (status = 204, description = "Terminated"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn terminate_upload(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath(id): ApiPath<Uuid>,
    headers: HeaderMap,
) -> Response {
    let terminated = async {
        check_version(&headers)?;
        Ok::<_, ApiError>(uc::terminate_upload(&app.services, &ctx, UploadId::from_uuid(id)).await?)
    };
    match terminated.await {
        Ok(()) => tus_response(StatusCode::NO_CONTENT, |_| {}),
        Err(err) => tus_error(err),
    }
}

fn name(header: &'static str) -> HeaderName {
    HeaderName::from_static(header)
}

/// A response with `Tus-Resumable`, as tus requires on every answer but `OPTIONS`'s error.
fn tus_response(status: StatusCode, headers: impl FnOnce(&mut HeaderMap)) -> Response {
    let mut response = status.into_response();
    let h = response.headers_mut();
    h.insert(
        name(tus::RESUMABLE),
        HeaderValue::from_static(tus::PROTOCOL_VERSION),
    );
    headers(h);
    response
}

fn tus_error(err: ApiError) -> Response {
    let mut response = err.into_response();
    response.headers_mut().insert(
        name(tus::RESUMABLE),
        HeaderValue::from_static(tus::PROTOCOL_VERSION),
    );
    response
}

fn progress_headers(h: &mut HeaderMap, progress: &Progress) {
    h.insert(name(tus::UPLOAD_OFFSET), HeaderValue::from(progress.offset));
    h.insert(name(tus::UPLOAD_LENGTH), HeaderValue::from(progress.length));
    if let Some(file) = progress.file
        && let Ok(value) = HeaderValue::try_from(file.as_uuid().to_string())
    {
        h.insert(name(headers::FILE_ID), value);
    }
}

/// tus clients send `Tus-Resumable` with the version they speak; only 1.0.0 is served.
fn check_version(headers: &HeaderMap) -> Result<(), ApiError> {
    match headers.get(tus::RESUMABLE) {
        Some(v) if v.as_bytes() != tus::PROTOCOL_VERSION.as_bytes() => Err(ApiError::new(
            ErrorCode::PreconditionFailed,
            format!("only tus {} is supported", tus::PROTOCOL_VERSION),
        )),
        _ => Ok(()),
    }
}

fn check_chunk_type(headers: &HeaderMap) -> Result<(), ApiError> {
    let essence = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map(str::trim);
    match essence {
        Some(t) if t.eq_ignore_ascii_case(tus::CHUNK_CONTENT_TYPE) => Ok(()),
        _ => Err(ApiError::new(
            ErrorCode::UnsupportedMediaType,
            format!("send chunks as {}", tus::CHUNK_CONTENT_TYPE),
        )),
    }
}

/// A required non-negative integer header.
fn number(headers: &HeaderMap, header: &str) -> Result<u64, ApiError> {
    headers
        .get(header)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse().ok())
        .ok_or_else(|| {
            ApiError::new(
                ErrorCode::InvalidRequest,
                format!("{header} must be a non-negative integer"),
            )
        })
}

/// What `Upload-Metadata` says about the upload.
#[derive(Debug, Default, PartialEq, Eq)]
struct Metadata {
    parent: Option<NodeId>,
    name: Option<String>,
    file: Option<NodeId>,
    mime_type: String,
}

impl Metadata {
    /// Parses `key base64value,key base64value`. Unknown keys are ignored, as tus allows.
    fn parse(value: Option<&HeaderValue>) -> Result<Self, ApiError> {
        let text = match value {
            Some(v) => v.to_str().map_err(|_| invalid_metadata())?,
            None => "",
        };
        let mut metadata = Metadata::default();
        let mut mime = None;
        for pair in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let (key, value) = pair.split_once(' ').unwrap_or((pair, ""));
            let value = decode(value)?;
            match key {
                tus::metadata::PARENT_ID => metadata.parent = Some(node_id(&value)?),
                tus::metadata::NAME => metadata.name = Some(value),
                tus::metadata::FILE_ID => metadata.file = Some(node_id(&value)?),
                tus::metadata::MIME_TYPE => mime = Some(HeaderValue::try_from(value)),
                _ => {}
            }
        }
        let mime = mime.transpose().map_err(|_| invalid_metadata())?;
        metadata.mime_type = mime_type(mime.as_ref());
        Ok(metadata)
    }
}

fn decode(value: &str) -> Result<String, ApiError> {
    let bytes = STANDARD
        .decode(value.trim())
        .map_err(|_| invalid_metadata())?;
    String::from_utf8(bytes).map_err(|_| invalid_metadata())
}

fn node_id(value: &str) -> Result<NodeId, ApiError> {
    Uuid::parse_str(value)
        .map(NodeId::from_uuid)
        .map_err(|_| invalid_metadata())
}

fn invalid_metadata() -> ApiError {
    ApiError::new(
        ErrorCode::InvalidRequest,
        "Upload-Metadata must be comma-separated `key base64value` pairs; parentId and fileId \
         are UUIDs",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b64(s: &str) -> String {
        STANDARD.encode(s)
    }

    #[test]
    fn metadata_names_the_target_and_type() {
        let parent = Uuid::from_u128(7);
        let header = format!(
            "parentId {},name {}, mimeType {},is_confidential",
            b64(&parent.to_string()),
            b64("report.pdf"),
            b64("application/pdf"),
        );
        let parsed = Metadata::parse(Some(&HeaderValue::try_from(header).unwrap())).unwrap();
        assert_eq!(
            parsed,
            Metadata {
                parent: Some(NodeId::from_uuid(parent)),
                name: Some("report.pdf".into()),
                file: None,
                mime_type: "application/pdf".into(),
            }
        );
        let none = Metadata::parse(None).unwrap();
        assert_eq!(none.mime_type, "application/octet-stream");
    }

    #[test]
    fn malformed_metadata_is_invalid() {
        for bad in [
            "name ***".to_owned(),
            format!("fileId {}", b64("not-a-uuid")),
            format!("name {}", STANDARD.encode([0xff, 0xfe])),
        ] {
            let header = HeaderValue::try_from(bad).unwrap();
            assert!(Metadata::parse(Some(&header)).is_err());
        }
    }
}
