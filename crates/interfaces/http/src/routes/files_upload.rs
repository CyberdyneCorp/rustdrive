//! `POST /v1/files?uploadType=media`: simple upload of at most 32 MiB (owned by W3-UPLOAD).
//! Reached through [`super::files_post`], which carries the OpenAPI annotation.

use axum::body::Body;
use rustdrive_api_types::files::{File, SimpleUploadQuery};

use super::prelude::*;

pub(crate) async fn upload_file(
    _caller: RequireScope<Write>,
    ApiQuery(_query): ApiQuery<SimpleUploadQuery>,
    _body: Body,
) -> ApiResult<(StatusCode, Json<File>)> {
    Err(ApiError::not_implemented("files.upload"))
}
