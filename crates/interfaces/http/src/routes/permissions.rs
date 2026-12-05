//! Grants on files and folders and ownership transfer (owned by W3-SHARING). Listing needs
//! `read` on the node, every change `manage` (403 otherwise, 404 without `read`). The rules
//! live in `rustdrive_application::usecases::sharing`; this file maps HTTP to them.

use axum::extract::State;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::sharing::{
    self as dto, CreatePermissionRequest, Permission, PermissionList, TransferOwnershipRequest,
    UpdatePermissionRequest,
};
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::usecases::access;
use rustdrive_application::usecases::sharing::grants::{self as uc, ListedGrant, NewGrant};
use rustdrive_application::usecases::sharing::transfer::{self, Transfer};
use rustdrive_application::{AppError, ErrorCode, RequestContext};
use rustdrive_domain::{
    self as domain, Access, GroupId, NodeId, OrgId, PermissionId, SubjectId, Timestamp,
};

use super::prelude::*;
use crate::conventions::{PageTokens, QueryBinding};
use crate::state::AppState;

/// Items per page when the client does not say.
const DEFAULT_PAGE_SIZE: u16 = 100;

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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    tokens: PageTokens,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<PageQuery>,
) -> ApiResult<Json<PermissionList>> {
    let binding = QueryBinding::new("permissions.list").param("fileId", &id.to_string());
    let now = app.services.clock.now();
    let page = page_request(&tokens, &ctx, &binding, query, now)?;
    let grants = uc::list(&app.services, &ctx, NodeId::from_uuid(id), &page).await?;
    Ok(Json(PermissionList {
        next_page_token: grants
            .next
            .map(|c| tokens.sign(ctx.tenant, &binding, &c, now))
            .transpose()?,
        permissions: grants.items.into_iter().map(listed_dto).collect(),
    }))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(body): ApiJson<CreatePermissionRequest>,
) -> ApiResult<(StatusCode, Json<Permission>)> {
    let node = NodeId::from_uuid(id);
    let subject = match subject_of(body.subject) {
        Ok(subject) => subject,
        Err(invalid) => {
            // Who may not manage the node learns nothing from the body: 404 or 403 first.
            access::authorize_node(&app.services, &ctx, node, Access::Manage).await?;
            return Err(invalid.into());
        }
    };
    let cmd = NewGrant {
        node,
        subject,
        role: role_of(body.role),
    };
    let grant = uc::grant(&app.services, &ctx, cmd).await?;
    Ok((StatusCode::CREATED, Json(grant_dto(grant, None))))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath((node, id)): ApiPath<(Uuid, Uuid)>,
    ApiJson(body): ApiJson<UpdatePermissionRequest>,
) -> ApiResult<Json<Permission>> {
    let grant = uc::change_role(
        &app.services,
        &ctx,
        NodeId::from_uuid(node),
        PermissionId::from_uuid(id),
        role_of(body.role),
    )
    .await?;
    Ok(Json(grant_dto(grant, None)))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath((node, id)): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    let (node, id) = (NodeId::from_uuid(node), PermissionId::from_uuid(id));
    uc::revoke(&app.services, &ctx, node, id).await?;
    Ok(StatusCode::NO_CONTENT)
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(body): ApiJson<TransferOwnershipRequest>,
) -> ApiResult<Json<Permission>> {
    let cmd = Transfer {
        node: NodeId::from_uuid(id),
        new_owner: SubjectId::new(body.new_owner),
        previous_owner_role: body.previous_owner_role.map(role_of),
    };
    let grant = transfer::transfer_ownership(&app.services, &ctx, cmd).await?;
    Ok(Json(grant_dto(grant, None)))
}

/// The page a listing asks for; its `pageToken` must have been signed for the same query.
pub(crate) fn page_request(
    tokens: &PageTokens,
    ctx: &RequestContext,
    binding: &QueryBinding,
    query: PageQuery,
    now: Timestamp,
) -> ApiResult<PageRequest> {
    let limit = query.page_size.unwrap_or(DEFAULT_PAGE_SIZE);
    let after = tokens.verify_opt(ctx.tenant, binding, query.page_token.as_deref(), now)?;
    Ok(match after {
        Some(cursor) => PageRequest::after(cursor, limit),
        None => PageRequest::first(limit),
    })
}

/// The subject a request names. A group is named by its UUID (422 `invalid_subject`
/// otherwise); whether the subject belongs to the tenant is the use case's to say.
fn subject_of(subject: dto::Subject) -> Result<domain::Subject, AppError> {
    Ok(match subject.kind {
        dto::SubjectType::User => domain::Subject::User(SubjectId::new(subject.id)),
        dto::SubjectType::Group => {
            let id = Uuid::parse_str(&subject.id).map_err(|_| {
                AppError::new(ErrorCode::InvalidSubject, "a group is named by its UUID")
            })?;
            domain::Subject::Group(GroupId::from_uuid(id))
        }
        dto::SubjectType::Org => domain::Subject::Org(OrgId::new(subject.id)),
    })
}

pub(crate) fn subject_type(kind: domain::SubjectKind) -> dto::SubjectType {
    match kind {
        domain::SubjectKind::User => dto::SubjectType::User,
        domain::SubjectKind::Group => dto::SubjectType::Group,
        domain::SubjectKind::Org => dto::SubjectType::Org,
    }
}

fn role_of(role: dto::ShareRole) -> domain::ShareRole {
    match role {
        dto::ShareRole::Viewer => domain::ShareRole::Viewer,
        dto::ShareRole::Commenter => domain::ShareRole::Commenter,
        dto::ShareRole::Editor => domain::ShareRole::Editor,
        dto::ShareRole::Owner => domain::ShareRole::Owner,
    }
}

pub(crate) fn role_dto(role: domain::ShareRole) -> dto::ShareRole {
    match role {
        domain::ShareRole::Viewer => dto::ShareRole::Viewer,
        domain::ShareRole::Commenter => dto::ShareRole::Commenter,
        domain::ShareRole::Editor => dto::ShareRole::Editor,
        domain::ShareRole::Owner => dto::ShareRole::Owner,
    }
}

fn listed_dto(listed: ListedGrant) -> Permission {
    grant_dto(listed.grant, listed.inherited_from)
}

fn grant_dto(grant: domain::Grant, inherited_from: Option<NodeId>) -> Permission {
    Permission {
        id: grant.id.as_uuid(),
        subject: dto::Subject {
            kind: subject_type(grant.subject.kind()),
            id: grant.subject.id_text(),
        },
        role: role_dto(grant.role),
        inherited_from: inherited_from.map(|n| n.as_uuid()),
        granted_by: grant.granted_by.as_str().to_owned(),
        granted_at: grant.granted_at,
    }
}
