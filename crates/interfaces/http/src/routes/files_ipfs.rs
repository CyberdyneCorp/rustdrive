//! IPFS pins of a file's current version (owned by W2-IPFS-PIN; ipfs-storage spec, decisions
//! C2, C3 and C7 of phase 6). Pinning and unpinning need `rustdrive:write`,
//! `drive.storage.pin_ipfs` and write access to the file: 404 when the caller cannot read it,
//! 403 when it can but lacks either. The pin carries the stored ciphertext only. With
//! `ipfs.mode = off` the routes answer 503 `unavailable`. Until W2-IPFS-PIN lands the handlers
//! answer 501 once the scope and permission pass.
#![allow(
    clippy::unused_async,
    reason = "contract stubs: the bodies land with their wave-2 streams"
)]

use rustdrive_api_types::storage::IpfsPin;
use rustdrive_application::AppError;

use super::prelude::*;
use crate::auth::PinIpfs;
use crate::publishing::PublishingPorts;

/// Pin the file's current version (its ciphertext) on IPFS; the pin completes in the
/// background (`ipfs.pinned` in the change feed).
#[utoipa::path(
    post,
    path = "/v1/files/{fileId}/ipfs/pin",
    tag = "storage",
    operation_id = "pinFile",
    params(("fileId" = Uuid, Path)),
    responses(
        (status = 202, description = "The pin, `pinning`", body = IpfsPin),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn pin_file(
    _caller: RequireScope<Write, PinIpfs>,
    _ports: PublishingPorts,
    ApiPath(_file_id): ApiPath<Uuid>,
) -> ApiResult<(StatusCode, Json<IpfsPin>)> {
    Err(AppError::not_implemented("ipfs.pin").into())
}

/// Remove Rustdrive's pin of the file's current version. Other IPFS nodes that fetched the
/// content may keep it.
#[utoipa::path(
    delete,
    path = "/v1/files/{fileId}/ipfs/pin",
    tag = "storage",
    operation_id = "unpinFile",
    params(("fileId" = Uuid, Path)),
    responses(
        (status = 202, description = "The pin, `unpinning`", body = IpfsPin),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn unpin_file(
    _caller: RequireScope<Write, PinIpfs>,
    ApiPath(_file_id): ApiPath<Uuid>,
) -> ApiResult<(StatusCode, Json<IpfsPin>)> {
    Err(AppError::not_implemented("ipfs.unpin").into())
}
