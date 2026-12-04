//! File versions (owned by W3-VERSIONS). The rules live in
//! `rustdrive_application::usecases::versions`; this file maps HTTP to them. Download an old
//! version with `GET /v1/files/{fileId}/content?versionId=`.

use axum::extract::State;
use rustdrive_api_types::versions::{
    ListVersionsQuery, UpdateVersionRequest, Version, VersionList,
};
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::usecases::versions::{
    self as uc, UpdateVersion, VersionRef, VersionView,
};
use rustdrive_domain::{NodeId, VersionId};

use super::prelude::*;
use crate::conventions::{PageTokens, QueryBinding};
use crate::state::AppState;

/// Versions per page when the client does not say.
const DEFAULT_PAGE_SIZE: u16 = 100;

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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    tokens: PageTokens,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<ListVersionsQuery>,
) -> ApiResult<Json<VersionList>> {
    let binding = QueryBinding::new("versions.list").param("fileId", &id.to_string());
    let now = app.services.clock.now();
    let after = tokens.verify_opt(ctx.tenant, &binding, query.page_token.as_deref(), now)?;
    let page = PageRequest {
        after,
        ..PageRequest::first(query.page_size.unwrap_or(DEFAULT_PAGE_SIZE))
    };
    let versions = uc::list_versions(&app.services, &ctx, NodeId::from_uuid(id), &page).await?;
    let next_page_token = versions
        .next
        .map(|cursor| tokens.sign(ctx.tenant, &binding, &cursor, now))
        .transpose()?;
    Ok(Json(VersionList {
        versions: versions.items.into_iter().map(version_dto).collect(),
        next_page_token,
    }))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    ApiPath(ids): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<Json<Version>> {
    let view = uc::get_version(&app.services, &ctx, version_ref(ids)).await?;
    Ok(Json(version_dto(view)))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath(ids): ApiPath<(Uuid, Uuid)>,
    ApiJson(request): ApiJson<UpdateVersionRequest>,
) -> ApiResult<Json<Version>> {
    let change = UpdateVersion {
        label: request.label,
        keep_forever: request.keep_forever,
    };
    let view = uc::update_version(&app.services, &ctx, version_ref(ids), change).await?;
    Ok(Json(version_dto(view)))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath(ids): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    uc::delete_version(&app.services, &ctx, version_ref(ids)).await?;
    Ok(StatusCode::NO_CONTENT)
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath(ids): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<(StatusCode, Json<Version>)> {
    let view = uc::restore_version(&app.services, &ctx, version_ref(ids)).await?;
    Ok((StatusCode::CREATED, Json(version_dto(view))))
}

fn version_ref((file, version): (Uuid, Uuid)) -> VersionRef {
    VersionRef {
        file: NodeId::from_uuid(file),
        version: VersionId::from_uuid(version),
    }
}

fn version_dto(view: VersionView) -> Version {
    let VersionView { version, current } = view;
    Version {
        id: version.id.as_uuid(),
        file_id: version.node.as_uuid(),
        number: version.number,
        size: version.size,
        mime_type: version.mime_type,
        label: version.label,
        keep_forever: version.keep_forever,
        current,
        created_by: version.created_by.as_str().to_owned(),
        created_at: version.created_at,
    }
}
