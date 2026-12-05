//! JSON Schemas for metadata namespaces (owned by W2-SCHEMAS; decision C13). Registering needs
//! scope `rustdrive:admin` and the `drive.admin.metadata_schemas` permission; any member reads
//! them (the web app builds its forms from them).

use axum::extract::State;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::metadata::{
    GetMetadataSchemaQuery, MetadataSchema, MetadataSchemaList, RegisterMetadataSchemaRequest,
};
use rustdrive_application::usecases::metadata_schemas as uc;
use rustdrive_domain as domain;

use super::permissions::page_request;
use super::prelude::*;
use crate::auth::AdminMetadataSchemas;
use crate::conventions::{PageTokens, QueryBinding};
use crate::state::AppState;

/// Register the namespace's next schema version; later writes to the namespace are validated
/// against it; documents already stored keep the version they were validated against. A schema
/// that is not valid draft 2020-12, or whose `$ref` points outside the schema itself, is 422
/// `schema_violation` (nothing is ever fetched); one over 64 KiB is 413.
#[utoipa::path(
    post,
    path = "/v1/metadata-schemas",
    tag = "metadata",
    operation_id = "registerMetadataSchema",
    request_body = RegisterMetadataSchemaRequest,
    responses(
        (status = 201, description = "The new schema version", body = MetadataSchema),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:admin"])),
)]
pub(crate) async fn register_metadata_schema(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Admin, AdminMetadataSchemas>,
    ApiJson(body): ApiJson<RegisterMetadataSchemaRequest>,
) -> ApiResult<(StatusCode, Json<MetadataSchema>)> {
    let schema = uc::register_schema(&app.services, &ctx, &body.namespace, body.schema).await?;
    Ok((StatusCode::CREATED, Json(schema_dto(schema))))
}

/// The latest schema of each namespace.
#[utoipa::path(
    get,
    path = "/v1/metadata-schemas",
    tag = "metadata",
    operation_id = "listMetadataSchemas",
    params(PageQuery),
    responses(
        (status = 200, description = "One page of schemas", body = MetadataSchemaList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn list_metadata_schemas(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    tokens: PageTokens,
    ApiQuery(query): ApiQuery<PageQuery>,
) -> ApiResult<Json<MetadataSchemaList>> {
    let binding = QueryBinding::new("metadata_schemas.list");
    let now = app.services.clock.now();
    let page = page_request(&tokens, &ctx, &binding, query, now)?;
    let schemas = uc::list_schemas(&app.services, &ctx, &page).await?;
    Ok(Json(MetadataSchemaList {
        next_page_token: schemas
            .next
            .map(|c| tokens.sign(ctx.tenant, &binding, &c, now))
            .transpose()?,
        schemas: schemas.items.into_iter().map(schema_dto).collect(),
    }))
}

/// One namespace's schema: the latest version, or `version`.
#[utoipa::path(
    get,
    path = "/v1/metadata-schemas/{namespace}",
    tag = "metadata",
    operation_id = "getMetadataSchema",
    params(("namespace" = String, Path, example = "legal.contract"), GetMetadataSchemaQuery),
    responses(
        (status = 200, description = "The schema", body = MetadataSchema),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn get_metadata_schema(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    ApiPath(namespace): ApiPath<String>,
    ApiQuery(query): ApiQuery<GetMetadataSchemaQuery>,
) -> ApiResult<Json<MetadataSchema>> {
    let schema = uc::get_schema(&app.services, &ctx, &namespace, query.version).await?;
    Ok(Json(schema_dto(schema)))
}

fn schema_dto(schema: domain::MetadataSchema) -> MetadataSchema {
    MetadataSchema {
        namespace: schema.namespace.as_str().to_owned(),
        version: schema.version,
        schema: schema.schema,
        created_by: schema.created_by.as_str().to_owned(),
        created_at: schema.created_at,
    }
}
