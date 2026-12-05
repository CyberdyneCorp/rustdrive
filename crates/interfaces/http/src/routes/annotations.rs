//! Anchored annotations on files (owned by W2-ANNOTATIONS; design D-3.5). Readers list them;
//! creating needs `comment`; the author edits the body; any commenter resolves or reopens; the
//! author or a manager deletes. A folder or shortcut answers 400; a bad anchor 422
//! `invalid_anchor`.

use rustdrive_api_types::annotations::{
    Annotation, AnnotationList, CreateAnnotationRequest, ListAnnotationsQuery,
    UpdateAnnotationRequest,
};

use super::prelude::*;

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
    _caller: RequireScope<Read>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiQuery(_query): ApiQuery<ListAnnotationsQuery>,
) -> ApiResult<Json<AnnotationList>> {
    Err(ApiError::not_implemented("annotations.list"))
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
    _caller: RequireScope<Write>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiJson(_body): ApiJson<CreateAnnotationRequest>,
) -> ApiResult<(StatusCode, Json<Annotation>)> {
    Err(ApiError::not_implemented("annotations.create"))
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
    _caller: RequireScope<Read>,
    ApiPath(_ids): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<Json<Annotation>> {
    Err(ApiError::not_implemented("annotations.get"))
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
    _caller: RequireScope<Write>,
    ApiPath(_ids): ApiPath<(Uuid, Uuid)>,
    ApiJson(_body): ApiJson<UpdateAnnotationRequest>,
) -> ApiResult<Json<Annotation>> {
    Err(ApiError::not_implemented("annotations.update"))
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
    _caller: RequireScope<Write>,
    ApiPath(_ids): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    Err(ApiError::not_implemented("annotations.delete"))
}
