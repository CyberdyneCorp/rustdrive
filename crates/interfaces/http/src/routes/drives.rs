//! Drives and shared-drive membership (owned by W2-TENANCY).

use rustdrive_api_types::PageQuery;
use rustdrive_api_types::drives::{
    CreateDriveRequest, Drive, DriveList, DriveMember, DriveMemberList, PutDriveMemberRequest,
    UpdateDriveRequest,
};

use super::prelude::*;

/// The drives the caller can read: their personal drive and shared drives they belong to.
#[utoipa::path(
    get,
    path = "/v1/drives",
    tag = "drives",
    operation_id = "listDrives",
    params(PageQuery),
    responses(
        (status = 200, description = "One page of drives", body = DriveList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn list_drives(
    _caller: RequireScope<Read>,
    ApiQuery(_query): ApiQuery<PageQuery>,
) -> ApiResult<Json<DriveList>> {
    Err(ApiError::not_implemented("drives.list"))
}

/// Create a shared drive (needs `drive.create_shared`); the caller becomes its organizer.
#[utoipa::path(
    post,
    path = "/v1/drives",
    tag = "drives",
    operation_id = "createDrive",
    request_body = CreateDriveRequest,
    responses(
        (status = 201, description = "The new drive", body = Drive),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn create_drive(
    _caller: RequireScope<Write>,
    ApiJson(_request): ApiJson<CreateDriveRequest>,
) -> ApiResult<(StatusCode, Json<Drive>)> {
    Err(ApiError::not_implemented("drives.create"))
}

/// Get a drive.
#[utoipa::path(
    get,
    path = "/v1/drives/{driveId}",
    tag = "drives",
    operation_id = "getDrive",
    params(("driveId" = Uuid, Path)),
    responses(
        (status = 200, description = "The drive", body = Drive),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn get_drive(
    _caller: RequireScope<Read>,
    ApiPath(_id): ApiPath<Uuid>,
) -> ApiResult<Json<Drive>> {
    Err(ApiError::not_implemented("drives.get"))
}

/// Rename a shared drive (organizers only).
#[utoipa::path(
    patch,
    path = "/v1/drives/{driveId}",
    tag = "drives",
    operation_id = "updateDrive",
    params(("driveId" = Uuid, Path)),
    request_body = UpdateDriveRequest,
    responses(
        (status = 200, description = "The updated drive", body = Drive),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn update_drive(
    _caller: RequireScope<Write>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiJson(_request): ApiJson<UpdateDriveRequest>,
) -> ApiResult<Json<Drive>> {
    Err(ApiError::not_implemented("drives.update"))
}

/// List a shared drive's members.
#[utoipa::path(
    get,
    path = "/v1/drives/{driveId}/members",
    tag = "drives",
    operation_id = "listDriveMembers",
    params(("driveId" = Uuid, Path), PageQuery),
    responses(
        (status = 200, description = "One page of members", body = DriveMemberList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn list_members(
    _caller: RequireScope<Read>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiQuery(_query): ApiQuery<PageQuery>,
) -> ApiResult<Json<DriveMemberList>> {
    Err(ApiError::not_implemented("drives.members.list"))
}

/// Add a member or change their role (organizers only).
#[utoipa::path(
    put,
    path = "/v1/drives/{driveId}/members/{subject}",
    tag = "drives",
    operation_id = "putDriveMember",
    params(("driveId" = Uuid, Path), ("subject" = String, Path, description = "User ID")),
    request_body = PutDriveMemberRequest,
    responses(
        (status = 200, description = "The member", body = DriveMember),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn put_member(
    _caller: RequireScope<Write>,
    ApiPath(_ids): ApiPath<(Uuid, String)>,
    ApiJson(_request): ApiJson<PutDriveMemberRequest>,
) -> ApiResult<Json<DriveMember>> {
    Err(ApiError::not_implemented("drives.members.put"))
}

/// Remove a member (organizers only).
#[utoipa::path(
    delete,
    path = "/v1/drives/{driveId}/members/{subject}",
    tag = "drives",
    operation_id = "removeDriveMember",
    params(("driveId" = Uuid, Path), ("subject" = String, Path, description = "User ID")),
    responses(
        (status = 204, description = "Removed"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn remove_member(
    _caller: RequireScope<Write>,
    ApiPath(_ids): ApiPath<(Uuid, String)>,
) -> ApiResult<StatusCode> {
    Err(ApiError::not_implemented("drives.members.remove"))
}
