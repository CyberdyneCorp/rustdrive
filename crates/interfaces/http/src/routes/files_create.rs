//! `POST /v1/files` with a JSON body: create a folder or shortcut (owned by W3-TREE).
//! Reached through [`super::files_post`], which carries the OpenAPI annotation.

use rustdrive_api_types::files::{CreateFileRequest, File};

use super::prelude::*;

pub(crate) async fn create_file(
    _caller: RequireScope<Write>,
    ApiJson(_request): ApiJson<CreateFileRequest>,
) -> ApiResult<(StatusCode, Json<File>)> {
    Err(ApiError::not_implemented("files.create"))
}
