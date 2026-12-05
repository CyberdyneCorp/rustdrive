//! Anchored annotations on files (owned by W2-ANNOTATIONS; design D-3.5). The rules live in
//! `rustdrive_application::usecases::annotations`; this file maps HTTP to them. Readers list
//! them; creating needs `comment`; the author edits the body; any commenter resolves or
//! reopens; the author or a manager deletes. A folder or shortcut answers 400; a bad anchor 422
//! `invalid_anchor`.

use axum::extract::State;
use rustdrive_api_types::annotations::{
    Anchor as AnchorDto, Annotation, AnnotationList, CreateAnnotationRequest, ListAnnotationsQuery,
    Resolution, UpdateAnnotationRequest,
};
use rustdrive_application::ports::AnnotationFilter;
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::usecases::annotations::{
    self as uc, AnnotationRef, AnnotationView, CreateAnnotation, UpdateAnnotation,
};
use rustdrive_domain::{Anchor, AnnotationId, NodeId, VersionId};

use super::prelude::*;
use crate::conventions::{PageTokens, QueryBinding};
use crate::state::AppState;

/// Annotations per page when the client does not say.
const DEFAULT_PAGE_SIZE: u16 = 100;

/// List a file's annotations, oldest first.
#[utoipa::path(
    get,
    path = "/v1/files/{fileId}/annotations",
    tag = "annotations",
    operation_id = "listAnnotations",
    params(("fileId" = Uuid, Path), ListAnnotationsQuery),
    responses(
        (status = 200, description = "One page of annotations", body = AnnotationList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn list_annotations(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    tokens: PageTokens,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<ListAnnotationsQuery>,
) -> ApiResult<Json<AnnotationList>> {
    let binding = list_binding(id, &query);
    let now = app.services.clock.now();
    let after = tokens.verify_opt(ctx.tenant, &binding, query.page_token.as_deref(), now)?;
    let page = PageRequest {
        after,
        ..PageRequest::first(query.page_size.unwrap_or(DEFAULT_PAGE_SIZE))
    };
    let filter = AnnotationFilter {
        version: query.version_id.map(VersionId::from_uuid),
        resolved: query.resolved,
    };
    let found =
        uc::list_annotations(&app.services, &ctx, NodeId::from_uuid(id), filter, &page).await?;
    let next_page_token = found
        .next
        .map(|cursor| tokens.sign(ctx.tenant, &binding, &cursor, now))
        .transpose()?;
    Ok(Json(AnnotationList {
        annotations: found.items.into_iter().map(annotation_dto).collect(),
        next_page_token,
    }))
}

/// Annotate the file's current version.
#[utoipa::path(
    post,
    path = "/v1/files/{fileId}/annotations",
    tag = "annotations",
    operation_id = "createAnnotation",
    params(("fileId" = Uuid, Path)),
    request_body = CreateAnnotationRequest,
    responses(
        (status = 201, description = "The new annotation", body = Annotation),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn create_annotation(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(request): ApiJson<CreateAnnotationRequest>,
) -> ApiResult<(StatusCode, Json<Annotation>)> {
    let cmd = CreateAnnotation {
        file: NodeId::from_uuid(id),
        anchor: request.anchor,
        body: request.body,
    };
    let view = uc::create_annotation(&app.services, &ctx, cmd).await?;
    Ok((StatusCode::CREATED, Json(annotation_dto(view))))
}

/// Read one annotation.
#[utoipa::path(
    get,
    path = "/v1/files/{fileId}/annotations/{annotationId}",
    tag = "annotations",
    operation_id = "getAnnotation",
    params(("fileId" = Uuid, Path), ("annotationId" = Uuid, Path)),
    responses(
        (status = 200, description = "The annotation", body = Annotation),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn get_annotation(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    ApiPath(ids): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<Json<Annotation>> {
    let view = uc::get_annotation(&app.services, &ctx, annotation_ref(ids)).await?;
    Ok(Json(annotation_dto(view)))
}

/// Edit the body (author), or resolve or reopen (any commenter).
#[utoipa::path(
    patch,
    path = "/v1/files/{fileId}/annotations/{annotationId}",
    tag = "annotations",
    operation_id = "updateAnnotation",
    params(("fileId" = Uuid, Path), ("annotationId" = Uuid, Path)),
    request_body = UpdateAnnotationRequest,
    responses(
        (status = 200, description = "The updated annotation", body = Annotation),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn update_annotation(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath(ids): ApiPath<(Uuid, Uuid)>,
    ApiJson(request): ApiJson<UpdateAnnotationRequest>,
) -> ApiResult<Json<Annotation>> {
    let change = UpdateAnnotation {
        body: request.body,
        resolved: request.resolved,
    };
    let view = uc::update_annotation(&app.services, &ctx, annotation_ref(ids), change).await?;
    Ok(Json(annotation_dto(view)))
}

/// Delete an annotation (author or manager).
#[utoipa::path(
    delete,
    path = "/v1/files/{fileId}/annotations/{annotationId}",
    tag = "annotations",
    operation_id = "deleteAnnotation",
    params(("fileId" = Uuid, Path), ("annotationId" = Uuid, Path)),
    responses(
        (status = 204, description = "Deleted"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn delete_annotation(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath(ids): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    uc::delete_annotation(&app.services, &ctx, annotation_ref(ids)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// A page token continues only the listing of the same file with the same filters.
fn list_binding(file: Uuid, query: &ListAnnotationsQuery) -> QueryBinding {
    let version = query.version_id.map(|v| v.to_string()).unwrap_or_default();
    let resolved = query.resolved.map(|r| r.to_string()).unwrap_or_default();
    QueryBinding::new("annotations.list")
        .param("fileId", &file.to_string())
        .param("versionId", &version)
        .param("resolved", &resolved)
}

fn annotation_ref((file, annotation): (Uuid, Uuid)) -> AnnotationRef {
    AnnotationRef {
        file: NodeId::from_uuid(file),
        annotation: AnnotationId::from_uuid(annotation),
    }
}

fn annotation_dto(view: AnnotationView) -> Annotation {
    let a = view.annotation;
    Annotation {
        id: a.id.as_uuid(),
        file_id: a.node.as_uuid(),
        version_id: a.version.as_uuid(),
        on_current_version: view.on_current_version,
        anchor: anchor_dto(a.anchor),
        body: a.body.into_value(),
        author: a.author.as_str().to_owned(),
        created_at: a.created_at,
        edited_at: a.edited_at,
        resolution: a.resolution.map(|r| Resolution {
            resolved_by: r.by.as_str().to_owned(),
            resolved_at: r.at,
        }),
    }
}

fn anchor_dto(anchor: Anchor) -> AnchorDto {
    match anchor {
        Anchor::TextRange { start, end } => AnchorDto::TextRange { start, end },
        Anchor::BBox { page, x, y, w, h } => AnchorDto::Bbox { page, x, y, w, h },
        Anchor::TimeRange { start_ms, end_ms } => AnchorDto::TimeRange { start_ms, end_ms },
    }
}
