//! Drives and shared-drive membership (owned by W2-TENANCY). The rules live in
//! `rustdrive_application::usecases::drives`; this file maps HTTP to them.

use axum::extract::State;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::drives::{
    self as dto, CreateDriveRequest, Drive, DriveList, DriveMember, DriveMemberList,
    PutDriveMemberRequest, UpdateDriveRequest,
};
use rustdrive_application::ports::page::{PageCursor, PageRequest};
use rustdrive_application::usecases::drives::{self as uc, DriveView};
use rustdrive_domain::{self as domain, DriveId, SubjectId};

use super::prelude::*;
use crate::state::AppState;

/// Items per page when the client does not say.
const DEFAULT_PAGE_SIZE: u16 = 100;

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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    ApiQuery(_query): ApiQuery<PageQuery>,
) -> ApiResult<Json<DriveList>> {
    // A caller reads a handful of drives, so the list is always one page.
    let views = uc::list_drives(&app.services, &ctx).await?;
    Ok(Json(DriveList {
        drives: views.into_iter().map(drive_dto).collect(),
        next_page_token: None,
    }))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write, crate::auth::CreateSharedDrive>,
    ApiJson(request): ApiJson<CreateDriveRequest>,
) -> ApiResult<(StatusCode, Json<Drive>)> {
    let view = uc::create_shared_drive(&app.services, &ctx, request.name).await?;
    Ok((StatusCode::CREATED, Json(drive_dto(view))))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<Json<Drive>> {
    let view = uc::get_drive(&app.services, &ctx, DriveId::from_uuid(id)).await?;
    Ok(Json(drive_dto(view)))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(request): ApiJson<UpdateDriveRequest>,
) -> ApiResult<Json<Drive>> {
    let id = DriveId::from_uuid(id);
    let view = match request.name {
        Some(name) => uc::rename_drive(&app.services, &ctx, id, name).await?,
        None => uc::get_drive(&app.services, &ctx, id).await?,
    };
    Ok(Json(drive_dto(view)))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<PageQuery>,
) -> ApiResult<Json<DriveMemberList>> {
    let page = page_request(query);
    let members = uc::list_members(&app.services, &ctx, DriveId::from_uuid(id), &page).await?;
    Ok(Json(DriveMemberList {
        next_page_token: members.next.map(|c| c.0),
        members: members.items.into_iter().map(member_dto).collect(),
    }))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath((id, subject)): ApiPath<(Uuid, String)>,
    ApiJson(request): ApiJson<PutDriveMemberRequest>,
) -> ApiResult<Json<DriveMember>> {
    let role = match request.role {
        dto::DriveRole::Member => domain::DriveRole::Member,
        dto::DriveRole::Organizer => domain::DriveRole::Organizer,
    };
    let id = DriveId::from_uuid(id);
    let member = uc::put_member(&app.services, &ctx, id, SubjectId::new(subject), role).await?;
    Ok(Json(member_dto(member)))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath((id, subject)): ApiPath<(Uuid, String)>,
) -> ApiResult<StatusCode> {
    let id = DriveId::from_uuid(id);
    uc::remove_member(&app.services, &ctx, id, &SubjectId::new(subject)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The repository's member cursor is the last subject listed. It is passed through as the page
/// token: it only positions a listing the caller may already read.
///
/// TODO(W2-CONV): once the page-token signer lands, verify the `pageToken` here and sign the
/// cursor that `list_members` returns as `next_page_token`, as `ports/page.rs` requires. This
/// changes the token's wire format.
fn page_request(query: PageQuery) -> PageRequest {
    let limit = query.page_size.unwrap_or(DEFAULT_PAGE_SIZE);
    match query.page_token {
        Some(token) => PageRequest::after(PageCursor(token), limit),
        None => PageRequest::first(limit),
    }
}

fn drive_dto(view: DriveView) -> Drive {
    let DriveView { drive, access } = view;
    let (kind, owner) = match drive.kind {
        domain::DriveKind::Personal { owner } => {
            (dto::DriveKind::Personal, Some(owner.as_str().to_owned()))
        }
        domain::DriveKind::Shared => (dto::DriveKind::Shared, None),
    };
    Drive {
        id: drive.id.as_uuid(),
        name: drive.name,
        kind,
        root_id: drive.root.as_uuid(),
        owner,
        access: match access {
            domain::Access::Read => dto::Access::Read,
            domain::Access::Write => dto::Access::Write,
            domain::Access::Manage => dto::Access::Manage,
        },
        created_at: drive.created_at,
    }
}

fn member_dto(member: domain::DriveMember) -> DriveMember {
    DriveMember {
        subject: member.subject.as_str().to_owned(),
        role: match member.role {
            domain::DriveRole::Member => dto::DriveRole::Member,
            domain::DriveRole::Organizer => dto::DriveRole::Organizer,
        },
        added_by: member.added_by.as_str().to_owned(),
        added_at: member.added_at,
    }
}
