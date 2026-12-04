//! `POST /v1/files` does two things: create a folder or shortcut (JSON body) and simple upload
//! (`?uploadType=media`, the body is the file). This dispatcher picks one and delegates, so the
//! tree stream owns `files_create.rs` and the upload stream owns `files_upload.rs`.

use axum::extract::{FromRequestParts, Request, State};
use axum::handler::Handler;
use axum::http::HeaderValue;
use axum::http::header::CONTENT_TYPE;
use axum::response::{IntoResponse, Response};
use rustdrive_api_types::files::{CreateFileRequest, File, UploadType};
use rustdrive_application::ErrorCode;

use super::prelude::*;
use super::{files_create, files_upload};
use crate::state::AppState;

/// Which handler serves a `POST /v1/files`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target {
    Create,
    Upload,
    /// An `uploadType` other than `media`.
    UnknownUploadType,
    /// No `uploadType` and not a JSON body.
    Unsupported,
}

/// `uploadType=media` selects the upload; otherwise the body must be JSON.
pub(crate) fn target(query: Option<&str>, content_type: Option<&HeaderValue>) -> Target {
    let upload_type = query
        .unwrap_or("")
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(key, _)| *key == "uploadType")
        .map(|(_, value)| value);
    match upload_type {
        Some("media") => Target::Upload,
        Some(_) => Target::UnknownUploadType,
        None if is_json(content_type) => Target::Create,
        None => Target::Unsupported,
    }
}

fn is_json(content_type: Option<&HeaderValue>) -> bool {
    content_type
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|essence| essence.trim().eq_ignore_ascii_case("application/json"))
}

/// Create a folder or shortcut, or upload a small file.
///
/// With a JSON body ([`CreateFileRequest`]) this creates a folder or shortcut. With
/// `uploadType=media` the body is the file's content (at most 32 MiB; larger files use
/// `POST /v1/uploads`), its `Content-Type` is the file's MIME type, and either `parentId` and
/// `name` (new file) or `fileId` (new version) are required. Accepts `Idempotency-Key` for the
/// JSON form only.
#[utoipa::path(
    post,
    path = "/v1/files",
    tag = "files",
    operation_id = "createFile",
    params(
        ("uploadType" = Option<UploadType>, Query, description = "`media` for a simple upload"),
        ("parentId" = Option<Uuid>, Query, description = "Upload: folder of the new file"),
        ("name" = Option<String>, Query, description = "Upload: name of the new file"),
        ("fileId" = Option<Uuid>, Query, description = "Upload: file to add a version to"),
    ),
    request_body(content(
        (CreateFileRequest = "application/json"),
        (Binary = "application/octet-stream"),
    )),
    responses(
        (status = 201, description = "Created", body = File),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn post_files(State(state): State<AppState>, request: Request) -> Response {
    let target = target(request.uri().query(), request.headers().get(CONTENT_TYPE));
    match target {
        Target::Create => {
            Handler::<_, AppState>::call(files_create::create_file, request, state).await
        }
        Target::Upload => {
            Handler::<_, AppState>::call(files_upload::upload_file, request, state).await
        }
        Target::UnknownUploadType => {
            let error = ApiError::new(ErrorCode::InvalidRequest, "uploadType must be `media`");
            reject_after_auth(&state, request, error).await
        }
        Target::Unsupported => {
            let error = ApiError::new(
                ErrorCode::UnsupportedMediaType,
                "send a JSON body, or the file with uploadType=media",
            );
            reject_after_auth(&state, request, error).await
        }
    }
}

/// Answers `error` only to an authenticated caller with write scope, so an unauthenticated
/// request gets 401 here as on every other route rather than a 400 or 415.
async fn reject_after_auth(state: &AppState, request: Request, error: ApiError) -> Response {
    let (mut parts, _body) = request.into_parts();
    match RequireScope::<Write>::from_request_parts(&mut parts, state).await {
        Ok(_) => error.into_response(),
        Err(rejection) => rejection.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json() -> HeaderValue {
        HeaderValue::from_static("application/json; charset=utf-8")
    }

    #[test]
    fn media_upload_wins_over_the_content_type() {
        let pdf = HeaderValue::from_static("application/pdf");
        assert_eq!(
            target(Some("uploadType=media&name=a.pdf"), Some(&pdf)),
            Target::Upload
        );
        assert_eq!(
            target(Some("name=x&uploadType=media"), Some(&json())),
            Target::Upload
        );
    }

    #[test]
    fn json_bodies_create_and_anything_else_is_unsupported() {
        assert_eq!(target(None, Some(&json())), Target::Create);
        assert_eq!(
            target(None, Some(&HeaderValue::from_static("text/plain"))),
            Target::Unsupported
        );
        assert_eq!(target(None, None), Target::Unsupported);
        assert_eq!(
            target(Some("uploadType=resumable"), None),
            Target::UnknownUploadType
        );
    }
}
