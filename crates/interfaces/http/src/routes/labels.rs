//! The tenant's label catalog (owned by W2-LABELS; labels spec, decision C13). Every member
//! lists labels; admins and members create them (guests 403); only admins rename, recolor and
//! delete them. Renaming and deleting change the whole tenant (a deletion detaches the label
//! from every node), so they need the `rustdrive:admin` scope like every other tenant-admin
//! operation: a token delegated without it cannot change the catalog.

use axum::extract::State;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::labels::{CreateLabelRequest, Label, LabelList, UpdateLabelRequest};
use rustdrive_application::usecases::labels::{self as uc, LabelChanges, NewLabel};
use rustdrive_domain::{self as domain, LabelId};

use super::permissions::page_request;
use super::prelude::*;
use crate::conventions::{PageTokens, QueryBinding};
use crate::state::AppState;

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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    tokens: PageTokens,
    ApiQuery(query): ApiQuery<PageQuery>,
) -> ApiResult<Json<LabelList>> {
    let binding = QueryBinding::new("labels.list");
    let now = app.services.clock.now();
    let page = page_request(&tokens, &ctx, &binding, query, now)?;
    let labels = uc::list_labels(&app.services, &ctx, &page).await?;
    Ok(Json(LabelList {
        next_page_token: labels
            .next
            .map(|c| tokens.sign(ctx.tenant, &binding, &c, now))
            .transpose()?,
        labels: labels.items.into_iter().map(label_dto).collect(),
    }))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiJson(body): ApiJson<CreateLabelRequest>,
) -> ApiResult<(StatusCode, Json<Label>)> {
    let cmd = NewLabel {
        name: body.name,
        color: body.color,
    };
    let label = uc::create_label(&app.services, &ctx, cmd).await?;
    Ok((StatusCode::CREATED, Json(label_dto(label))))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin>,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(body): ApiJson<UpdateLabelRequest>,
) -> ApiResult<Json<Label>> {
    let changes = LabelChanges {
        name: body.name,
        color: body.color,
    };
    let label = uc::update_label(&app.services, &ctx, LabelId::from_uuid(id), changes).await?;
    Ok(Json(label_dto(label)))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin>,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    uc::delete_label(&app.services, &ctx, LabelId::from_uuid(id)).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) fn label_dto(label: domain::Label) -> Label {
    Label {
        id: label.id.as_uuid(),
        name: label.name.as_str().to_owned(),
        color: label.color.as_str().to_owned(),
        created_by: label.created_by.as_str().to_owned(),
        created_at: label.created_at,
    }
}
