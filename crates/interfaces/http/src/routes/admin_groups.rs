//! Groups of users (decision B5, owned by W3-SHARING). Needs scope `rustdrive:admin` and the
//! `drive.admin.groups` permission (403 otherwise, recorded as an `authz.denied` event).
//! Membership changes reach the authorization graph through the relationship outbox.

use axum::extract::State;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::sharing::{
    CreateGroupRequest, Group, GroupList, GroupMember, GroupMemberList,
};
use rustdrive_application::usecases::sharing::groups as uc;
use rustdrive_domain::{self as domain, GroupId, SubjectId};

use super::permissions::page_request;
use super::prelude::*;
use crate::auth::AdminGroups;
use crate::conventions::{PageTokens, QueryBinding};
use crate::state::AppState;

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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin, AdminGroups>,
    tokens: PageTokens,
    ApiQuery(query): ApiQuery<PageQuery>,
) -> ApiResult<Json<GroupList>> {
    let binding = QueryBinding::new("groups.list");
    let now = app.services.clock.now();
    let page = page_request(&tokens, &ctx, &binding, query, now)?;
    let groups = uc::list_groups(&app.services, &ctx, &page).await?;
    Ok(Json(GroupList {
        next_page_token: groups
            .next
            .map(|c| tokens.sign(ctx.tenant, &binding, &c, now))
            .transpose()?,
        groups: groups.items.into_iter().map(group_dto).collect(),
    }))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin, AdminGroups>,
    ApiJson(body): ApiJson<CreateGroupRequest>,
) -> ApiResult<(StatusCode, Json<Group>)> {
    let group = uc::create_group(&app.services, &ctx, &body.name).await?;
    Ok((StatusCode::CREATED, Json(group_dto(group))))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin, AdminGroups>,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    uc::delete_group(&app.services, &ctx, GroupId::from_uuid(id)).await?;
    Ok(StatusCode::NO_CONTENT)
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin, AdminGroups>,
    tokens: PageTokens,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<PageQuery>,
) -> ApiResult<Json<GroupMemberList>> {
    let binding = QueryBinding::new("groups.members.list").param("groupId", &id.to_string());
    let now = app.services.clock.now();
    let page = page_request(&tokens, &ctx, &binding, query, now)?;
    let members = uc::list_members(&app.services, &ctx, GroupId::from_uuid(id), &page).await?;
    Ok(Json(GroupMemberList {
        next_page_token: members
            .next
            .map(|c| tokens.sign(ctx.tenant, &binding, &c, now))
            .transpose()?,
        members: members.items.into_iter().map(member_dto).collect(),
    }))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin, AdminGroups>,
    ApiPath((id, subject)): ApiPath<(Uuid, String)>,
) -> ApiResult<Json<GroupMember>> {
    let group = GroupId::from_uuid(id);
    let member = uc::add_member(&app.services, &ctx, group, SubjectId::new(subject)).await?;
    Ok(Json(member_dto(member)))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin, AdminGroups>,
    ApiPath((id, subject)): ApiPath<(Uuid, String)>,
) -> ApiResult<StatusCode> {
    let group = GroupId::from_uuid(id);
    uc::remove_member(&app.services, &ctx, group, &SubjectId::new(subject)).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn group_dto(summary: domain::GroupSummary) -> Group {
    let group = summary.group;
    Group {
        id: group.id.as_uuid(),
        name: group.name,
        member_count: summary.members,
        created_by: group.created_by.as_str().to_owned(),
        created_at: group.created_at,
    }
}

fn member_dto(member: domain::GroupMember) -> GroupMember {
    GroupMember {
        subject: member.subject.as_str().to_owned(),
        added_by: member.added_by.as_str().to_owned(),
        added_at: member.added_at,
    }
}
