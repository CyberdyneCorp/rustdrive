//! Grants on files and folders and ownership transfer (owned by W3-SHARING). Listing needs
//! `read` on the node, every change `manage` (403 otherwise, 404 without `read`).

use rustdrive_api_types::PageQuery;
use rustdrive_api_types::sharing::{
    CreatePermissionRequest, Permission, PermissionList, TransferOwnershipRequest,
    UpdatePermissionRequest,
};

use super::prelude::*;

/// List a node's grants: direct ones, then inherited ones with the folder they come from.
#[utoipa::path(
    get,
    path = "/v1/files/{fileId}/permissions",
    tag = "sharing",
    operation_id = "listPermissions",
    params(("fileId" = Uuid, Path), PageQuery),
    responses(
        (status = 200, description = "One page of grants", body = PermissionList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn list_permissions(
    _caller: RequireScope<Read>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiQuery(_query): ApiQuery<PageQuery>,
) -> ApiResult<Json<PermissionList>> {
    Err(ApiError::not_implemented("permissions.list"))
}

/// Grant a role to a user, group or the organization. The grant is in force when this
/// returns; 503 if the authorization service did not confirm it (nothing is kept).
#[utoipa::path(
    post,
    path = "/v1/files/{fileId}/permissions",
    tag = "sharing",
    operation_id = "createPermission",
    params(("fileId" = Uuid, Path)),
    request_body = CreatePermissionRequest,
    responses(
        (status = 201, description = "The new grant", body = Permission),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn create_permission(
    _caller: RequireScope<Write>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiJson(_body): ApiJson<CreatePermissionRequest>,
) -> ApiResult<(StatusCode, Json<Permission>)> {
    Err(ApiError::not_implemented("permissions.create"))
}

/// Change a direct grant's role. 409 `last_owner` for the only owner of a personal-drive node;
/// 409 `conflict` for an inherited grant.
#[utoipa::path(
    patch,
    path = "/v1/files/{fileId}/permissions/{permissionId}",
    tag = "sharing",
    operation_id = "updatePermission",
    params(("fileId" = Uuid, Path), ("permissionId" = Uuid, Path)),
    request_body = UpdatePermissionRequest,
    responses(
        (status = 200, description = "The changed grant", body = Permission),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn update_permission(
    _caller: RequireScope<Write>,
    ApiPath(_ids): ApiPath<(Uuid, Uuid)>,
    ApiJson(_body): ApiJson<UpdatePermissionRequest>,
) -> ApiResult<Json<Permission>> {
    Err(ApiError::not_implemented("permissions.update"))
}

/// Revoke a direct grant; the access it gave ends when this returns.
#[utoipa::path(
    delete,
    path = "/v1/files/{fileId}/permissions/{permissionId}",
    tag = "sharing",
    operation_id = "deletePermission",
    params(("fileId" = Uuid, Path), ("permissionId" = Uuid, Path)),
    responses(
        (status = 204, description = "Revoked"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn delete_permission(
    _caller: RequireScope<Write>,
    ApiPath(_ids): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    Err(ApiError::not_implemented("permissions.delete"))
}

/// Make another user of the tenant the node's owner (personal drives; owner only). The
/// previous owner keeps `editor` unless the request names another role.
#[utoipa::path(
    post,
    path = "/v1/files/{fileId}/transfer-ownership",
    tag = "sharing",
    operation_id = "transferOwnership",
    params(("fileId" = Uuid, Path)),
    request_body = TransferOwnershipRequest,
    responses(
        (status = 200, description = "The new owner's grant", body = Permission),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn transfer_ownership(
    _caller: RequireScope<Write>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiJson(_body): ApiJson<TransferOwnershipRequest>,
) -> ApiResult<Json<Permission>> {
    Err(ApiError::not_implemented("permissions.transfer_ownership"))
}
