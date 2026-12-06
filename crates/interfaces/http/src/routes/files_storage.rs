//! A file's storage state (owned by W2-IPFS-PIN; ipfs-storage and arweave-storage specs,
//! decision C2 of phase 6): `rustdrive:read` and read access (404 otherwise). `shredded` is
//! derived from the blob's state. Until W2-IPFS-PIN lands the handler answers 501.
#![allow(
    clippy::unused_async,
    reason = "contract stubs: the bodies land with their wave-2 streams"
)]

use rustdrive_api_types::storage::FileStorage;
use rustdrive_application::AppError;

use super::prelude::*;

/// Where the file is stored: RustFS, its IPFS pins and its Arweave archives.
#[utoipa::path(
    get,
    path = "/v1/files/{fileId}/storage",
    tag = "storage",
    operation_id = "getFileStorage",
    params(("fileId" = Uuid, Path)),
    responses(
        (status = 200, description = "The storage state", body = FileStorage),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn get_file_storage(
    _caller: RequireScope<Read>,
    ApiPath(_file_id): ApiPath<Uuid>,
) -> ApiResult<Json<FileStorage>> {
    Err(AppError::not_implemented("storage.get").into())
}
