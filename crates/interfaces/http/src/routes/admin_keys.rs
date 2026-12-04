//! Key rotation and crypto-shredding (owned by W3-KEYS). Needs `drive.admin.keys`.

use rustdrive_api_types::admin::{KeyRotation, KeyStatus, ShredRequest};

use super::prelude::*;

/// The tenant's KEK versions and the latest rotation.
#[utoipa::path(
    get,
    path = "/v1/admin/keys",
    tag = "admin",
    operation_id = "keyStatus",
    responses(
        (status = 200, description = "Key status", body = KeyStatus),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn key_status(_caller: RequireScope<Admin>) -> ApiResult<Json<KeyStatus>> {
    Err(ApiError::not_implemented("keys.status"))
}

/// Start rotating the tenant KEK: a resumable job re-wraps every DEK.
#[utoipa::path(
    post,
    path = "/v1/admin/keys/rotate",
    tag = "admin",
    operation_id = "rotateKeys",
    responses(
        (status = 202, description = "Rotation started", body = KeyRotation),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn rotate_keys(
    _caller: RequireScope<Admin>,
) -> ApiResult<(StatusCode, Json<KeyRotation>)> {
    Err(ApiError::not_implemented("keys.rotate"))
}

/// Crypto-shred a blob's DEK or the whole tenant's KEK. Irreversible; audited.
#[utoipa::path(
    post,
    path = "/v1/admin/keys/shred",
    tag = "admin",
    operation_id = "shredKeys",
    request_body = ShredRequest,
    responses(
        (status = 204, description = "Shredded"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn shred(
    _caller: RequireScope<Admin>,
    ApiJson(_request): ApiJson<ShredRequest>,
) -> ApiResult<StatusCode> {
    Err(ApiError::not_implemented("keys.shred"))
}
