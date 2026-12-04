//! File versions (owned by W3-VERSIONS). Download an old version with
//! `GET /v1/files/{fileId}/content?versionId=`.

use rustdrive_api_types::versions::{
    ListVersionsQuery, UpdateVersionRequest, Version, VersionList,
};

use super::prelude::*;

/// List a file's versions, newest first.
#[utoipa::path(
    get,
    path = "/v1/files/{fileId}/versions",
    tag = "versions",
    operation_id = "listVersions",
    params(("fileId" = Uuid, Path), ListVersionsQuery),
    responses(
        (status = 200, description = "One page of versions", body = VersionList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn list_versions(
    _caller: RequireScope<Read>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiQuery(_query): ApiQuery<ListVersionsQuery>,
) -> ApiResult<Json<VersionList>> {
    Err(ApiError::not_implemented("versions.list"))
}

/// Get one version.
#[utoipa::path(
    get,
    path = "/v1/files/{fileId}/versions/{versionId}",
    tag = "versions",
    operation_id = "getVersion",
    params(("fileId" = Uuid, Path), ("versionId" = Uuid, Path)),
    responses(
        (status = 200, description = "The version", body = Version),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn get_version(
    _caller: RequireScope<Read>,
    ApiPath(_ids): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<Json<Version>> {
    Err(ApiError::not_implemented("versions.get"))
}

/// Label a version or keep it forever.
#[utoipa::path(
    patch,
    path = "/v1/files/{fileId}/versions/{versionId}",
    tag = "versions",
    operation_id = "updateVersion",
    params(("fileId" = Uuid, Path), ("versionId" = Uuid, Path)),
    request_body = UpdateVersionRequest,
    responses(
        (status = 200, description = "The updated version", body = Version),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn update_version(
    _caller: RequireScope<Write>,
    ApiPath(_ids): ApiPath<(Uuid, Uuid)>,
    ApiJson(_request): ApiJson<UpdateVersionRequest>,
) -> ApiResult<Json<Version>> {
    Err(ApiError::not_implemented("versions.update"))
}

/// Delete a version that is not the current one (manage access only; 409 for the current).
#[utoipa::path(
    delete,
    path = "/v1/files/{fileId}/versions/{versionId}",
    tag = "versions",
    operation_id = "deleteVersion",
    params(("fileId" = Uuid, Path), ("versionId" = Uuid, Path)),
    responses(
        (status = 204, description = "Deleted"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn delete_version(
    _caller: RequireScope<Write>,
    ApiPath(_ids): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    Err(ApiError::not_implemented("versions.delete"))
}

/// Make an old version current again by copying it into a new version.
#[utoipa::path(
    post,
    path = "/v1/files/{fileId}/versions/{versionId}/restore",
    tag = "versions",
    operation_id = "restoreVersion",
    params(("fileId" = Uuid, Path), ("versionId" = Uuid, Path)),
    responses(
        (status = 201, description = "The new current version", body = Version),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn restore_version(
    _caller: RequireScope<Write>,
    ApiPath(_ids): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<(StatusCode, Json<Version>)> {
    Err(ApiError::not_implemented("versions.restore"))
}
