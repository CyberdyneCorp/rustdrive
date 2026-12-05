//! JSON Schemas for metadata namespaces (owned by W2-SCHEMAS; decision C13). Registering needs
//! scope `rustdrive:admin` and the `drive.admin.metadata_schemas` permission; any member reads
//! them (the web app builds its forms from them).

use rustdrive_api_types::PageQuery;
use rustdrive_api_types::metadata::{
    GetMetadataSchemaQuery, MetadataSchema, MetadataSchemaList, RegisterMetadataSchemaRequest,
};

use super::prelude::*;
use crate::auth::AdminMetadataSchemas;

/// Register the namespace's next schema version; later writes to the namespace are validated
/// against it. A schema that is itself invalid is 422 `schema_violation`.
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
    _caller: RequireScope<Admin, AdminMetadataSchemas>,
    ApiJson(_body): ApiJson<RegisterMetadataSchemaRequest>,
) -> ApiResult<(StatusCode, Json<MetadataSchema>)> {
    Err(ApiError::not_implemented("metadata_schemas.register"))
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
    _caller: RequireScope<Read>,
    ApiQuery(_query): ApiQuery<PageQuery>,
) -> ApiResult<Json<MetadataSchemaList>> {
    Err(ApiError::not_implemented("metadata_schemas.list"))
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
    _caller: RequireScope<Read>,
    ApiPath(_namespace): ApiPath<String>,
    ApiQuery(_query): ApiQuery<GetMetadataSchemaQuery>,
) -> ApiResult<Json<MetadataSchema>> {
    Err(ApiError::not_implemented("metadata_schemas.get"))
}
