//! Groups of users (decision B5, owned by W3-SHARING). Needs scope `rustdrive:admin` and the
//! `drive.admin.groups` permission (403 otherwise, recorded as an `authz.denied` event).
//! Membership changes reach the authorization graph through the relationship outbox.

use rustdrive_api_types::PageQuery;
use rustdrive_api_types::sharing::{
    CreateGroupRequest, Group, GroupList, GroupMember, GroupMemberList,
};

use super::prelude::*;
use crate::auth::AdminGroups;

/// List the tenant's groups.
#[utoipa::path(
    get,
    path = "/v1/admin/groups",
    tag = "admin",
    operation_id = "listGroups",
    params(PageQuery),
    responses(
        (status = 200, description = "One page of groups", body = GroupList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn list_groups(
    _caller: RequireScope<Admin, AdminGroups>,
    ApiQuery(_query): ApiQuery<PageQuery>,
) -> ApiResult<Json<GroupList>> {
    Err(ApiError::not_implemented("groups.list"))
}

/// Create a group; names are unique within the tenant (409 otherwise).
#[utoipa::path(
    post,
    path = "/v1/admin/groups",
    tag = "admin",
    operation_id = "createGroup",
    request_body = CreateGroupRequest,
    responses(
        (status = 201, description = "The new group", body = Group),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn create_group(
    _caller: RequireScope<Admin, AdminGroups>,
    ApiJson(_body): ApiJson<CreateGroupRequest>,
) -> ApiResult<(StatusCode, Json<Group>)> {
    Err(ApiError::not_implemented("groups.create"))
}

/// Delete a group; every grant made to it ends.
#[utoipa::path(
    delete,
    path = "/v1/admin/groups/{groupId}",
    tag = "admin",
    operation_id = "deleteGroup",
    params(("groupId" = Uuid, Path)),
    responses(
        (status = 204, description = "Deleted"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn delete_group(
    _caller: RequireScope<Admin, AdminGroups>,
    ApiPath(_id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    Err(ApiError::not_implemented("groups.delete"))
}

/// List a group's members.
#[utoipa::path(
    get,
    path = "/v1/admin/groups/{groupId}/members",
    tag = "admin",
    operation_id = "listGroupMembers",
    params(("groupId" = Uuid, Path), PageQuery),
    responses(
        (status = 200, description = "One page of members", body = GroupMemberList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn list_group_members(
    _caller: RequireScope<Admin, AdminGroups>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiQuery(_query): ApiQuery<PageQuery>,
) -> ApiResult<Json<GroupMemberList>> {
    Err(ApiError::not_implemented("groups.members.list"))
}

/// Add a user to a group (idempotent).
#[utoipa::path(
    put,
    path = "/v1/admin/groups/{groupId}/members/{subject}",
    tag = "admin",
    operation_id = "putGroupMember",
    params(("groupId" = Uuid, Path), ("subject" = String, Path)),
    responses(
        (status = 200, description = "The member", body = GroupMember),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn put_group_member(
    _caller: RequireScope<Admin, AdminGroups>,
    ApiPath(_ids): ApiPath<(Uuid, String)>,
) -> ApiResult<Json<GroupMember>> {
    Err(ApiError::not_implemented("groups.members.put"))
}

/// Remove a user from a group.
#[utoipa::path(
    delete,
    path = "/v1/admin/groups/{groupId}/members/{subject}",
    tag = "admin",
    operation_id = "removeGroupMember",
    params(("groupId" = Uuid, Path), ("subject" = String, Path)),
    responses(
        (status = 204, description = "Removed"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn remove_group_member(
    _caller: RequireScope<Admin, AdminGroups>,
    ApiPath(_ids): ApiPath<(Uuid, String)>,
) -> ApiResult<StatusCode> {
    Err(ApiError::not_implemented("groups.members.remove"))
}
