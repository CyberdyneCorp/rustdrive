//! Namespaced metadata documents on files and folders (owned by W2-METADATA; design D-3.2,
//! decisions C3 to C5). Reading needs `read` on the node, writing `write`; the namespace write
//! rule (`hook.*` and `system.*` are not the caller's) answers 403. `system.labels` is virtual:
//! reading it is 404, writing it 403. Writes honor `If-Match` with the document's `ETag`.

use serde_json::Value;

use rustdrive_api_types::metadata::MetadataDocument;

use super::prelude::*;

/// Read one namespace's document.
#[utoipa::path(
    get,
    path = "/v1/files/{fileId}/metadata/{namespace}",
    tag = "metadata",
    operation_id = "getMetadata",
    params(("fileId" = Uuid, Path), ("namespace" = String, Path, example = "legal.contract")),
    responses(
        (status = 200, description = "The document; `ETag` names its revision", body = MetadataDocument),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn get_metadata(
    _caller: RequireScope<Read>,
    ApiPath(_ids): ApiPath<(Uuid, String)>,
) -> ApiResult<Json<MetadataDocument>> {
    Err(ApiError::not_implemented("metadata.get"))
}

/// Replace one namespace's document with a JSON object of at most 64 KiB (413 above). A
/// namespace with a registered schema validates it (422 `schema_violation`).
#[utoipa::path(
    put,
    path = "/v1/files/{fileId}/metadata/{namespace}",
    tag = "metadata",
    operation_id = "putMetadata",
    params(("fileId" = Uuid, Path), ("namespace" = String, Path, example = "legal.contract")),
    request_body(content = Object, description = "The whole document"),
    responses(
        (status = 200, description = "The stored document", body = MetadataDocument),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn put_metadata(
    _caller: RequireScope<Write>,
    ApiPath(_ids): ApiPath<(Uuid, String)>,
    ApiJson(_doc): ApiJson<Value>,
) -> ApiResult<Json<MetadataDocument>> {
    Err(ApiError::not_implemented("metadata.put"))
}

/// Merge an RFC 7396 patch into one namespace's document (`null` removes a member). The merged
/// document is what the size limit and the schema check.
#[utoipa::path(
    patch,
    path = "/v1/files/{fileId}/metadata/{namespace}",
    tag = "metadata",
    operation_id = "patchMetadata",
    params(("fileId" = Uuid, Path), ("namespace" = String, Path, example = "legal.contract")),
    request_body(content = Object, content_type = "application/merge-patch+json"),
    responses(
        (status = 200, description = "The merged document", body = MetadataDocument),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn patch_metadata(
    _caller: RequireScope<Write>,
    ApiPath(_ids): ApiPath<(Uuid, String)>,
) -> ApiResult<Json<MetadataDocument>> {
    Err(ApiError::not_implemented("metadata.patch"))
}

/// Delete one namespace's document.
#[utoipa::path(
    delete,
    path = "/v1/files/{fileId}/metadata/{namespace}",
    tag = "metadata",
    operation_id = "deleteMetadata",
    params(("fileId" = Uuid, Path), ("namespace" = String, Path, example = "legal.contract")),
    responses(
        (status = 204, description = "Deleted"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn delete_metadata(
    _caller: RequireScope<Write>,
    ApiPath(_ids): ApiPath<(Uuid, String)>,
) -> ApiResult<StatusCode> {
    Err(ApiError::not_implemented("metadata.delete"))
}
