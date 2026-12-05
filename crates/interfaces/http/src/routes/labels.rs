//! The tenant's label catalog (owned by W2-LABELS; labels spec, decision C13). Every member
//! lists labels; admins and members create them (guests 403); only admins rename, recolor and
//! delete them. Renaming and deleting change the whole tenant (a deletion detaches the label
//! from every node), so they need the `rustdrive:admin` scope like every other tenant-admin
//! operation: a token delegated without it cannot change the catalog.

use rustdrive_api_types::PageQuery;
use rustdrive_api_types::labels::{CreateLabelRequest, Label, LabelList, UpdateLabelRequest};

use super::prelude::*;

/// List the tenant's labels by name.
#[utoipa::path(
    get,
    path = "/v1/labels",
    tag = "labels",
    operation_id = "listLabels",
    params(PageQuery),
    responses(
        (status = 200, description = "One page of labels", body = LabelList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn list_labels(
    _caller: RequireScope<Read>,
    ApiQuery(_query): ApiQuery<PageQuery>,
) -> ApiResult<Json<LabelList>> {
    Err(ApiError::not_implemented("labels.list"))
}

/// Create a label; names are unique in the tenant ignoring case (409 `name_conflict`).
#[utoipa::path(
    post,
    path = "/v1/labels",
    tag = "labels",
    operation_id = "createLabel",
    request_body = CreateLabelRequest,
    responses(
        (status = 201, description = "The new label", body = Label),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn create_label(
    _caller: RequireScope<Write>,
    ApiJson(_body): ApiJson<CreateLabelRequest>,
) -> ApiResult<(StatusCode, Json<Label>)> {
    Err(ApiError::not_implemented("labels.create"))
}

/// Rename or recolor a label (admins).
#[utoipa::path(
    patch,
    path = "/v1/labels/{labelId}",
    tag = "labels",
    operation_id = "updateLabel",
    params(("labelId" = Uuid, Path)),
    request_body = UpdateLabelRequest,
    responses(
        (status = 200, description = "The updated label", body = Label),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn update_label(
    _caller: RequireScope<Admin>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiJson(_body): ApiJson<UpdateLabelRequest>,
) -> ApiResult<Json<Label>> {
    Err(ApiError::not_implemented("labels.update"))
}

/// Delete a label (admins); it leaves every node it was on.
#[utoipa::path(
    delete,
    path = "/v1/labels/{labelId}",
    tag = "labels",
    operation_id = "deleteLabel",
    params(("labelId" = Uuid, Path)),
    responses(
        (status = 204, description = "Deleted"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn delete_label(
    _caller: RequireScope<Admin>,
    ApiPath(_id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    Err(ApiError::not_implemented("labels.delete"))
}
