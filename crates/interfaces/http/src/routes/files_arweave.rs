//! Arweave archives of a file's current version (owned by W2-ARCHIVE; arweave-storage spec,
//! decisions C8, C10 and C12 of phase 6). `rustdrive:write`, `drive.storage.arweave_upload`
//! and write access to the file. The first call answers an estimate with a confirmation token
//! and uploads nothing; the call with the token reserves the credits (402
//! `insufficient_credits` when short) and starts the upload. With `arweave.mode = off` the
//! route answers 503 `unavailable`. Until W2-ARCHIVE lands the handler answers 501 once the
//! scope and permission pass.
#![allow(
    clippy::unused_async,
    reason = "contract stubs: the bodies land with their wave-2 streams"
)]

use axum::response::Response;
use rustdrive_api_types::storage::{ArchiveEstimate, ArchiveRequest, ArweaveArchive};
use rustdrive_application::AppError;

use super::prelude::*;
use crate::auth::ArweaveUpload;
use crate::publishing::PublishingPorts;

/// Estimate, then (with the estimate's token) archive the file's current version to Arweave:
/// its ciphertext (`full`) or a proof of existence (`anchor`). Permanent.
#[utoipa::path(
    post,
    path = "/v1/files/{fileId}/arweave",
    tag = "storage",
    operation_id = "archiveFile",
    params(("fileId" = Uuid, Path)),
    request_body = ArchiveRequest,
    responses(
        (status = 200, description = "The estimate and its confirmation token; nothing uploaded", body = ArchiveEstimate),
        (status = 202, description = "The archive, `pending`", body = ArweaveArchive),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn archive_file(
    _caller: RequireScope<Write, ArweaveUpload>,
    _ports: PublishingPorts,
    ApiPath(_file_id): ApiPath<Uuid>,
    ApiJson(_body): ApiJson<ArchiveRequest>,
) -> ApiResult<Response> {
    Err(AppError::not_implemented("arweave.archive").into())
}
