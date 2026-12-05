//! Namespaced metadata documents on files and folders (owned by W2-METADATA; design D-3.2,
//! decisions C3 to C5). Reading needs `read` on the node, writing `write`; the namespace write
//! rule (`hook.*` and `system.*` are not the caller's) answers 403. `system.labels` is virtual:
//! reading it is 404, writing it 403. Writes honor `If-Match` with the document's `ETag`.

use axum::extract::State;
use rustdrive_api_types::metadata::MetadataDocument;
use rustdrive_application::usecases::metadata::{
    self as uc, Change, DeleteMetadata, WriteMetadata,
};
use rustdrive_application::{AppError, ErrorCode};
use rustdrive_domain::{MetadataEntry, MetadataWriter, NodeId};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::prelude::*;
use crate::conventions::{EntityTag, IfMatch, Tagged};
use crate::state::AppState;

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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    ApiPath((id, namespace)): ApiPath<(Uuid, String)>,
) -> ApiResult<Tagged<Json<MetadataDocument>>> {
    let entry = uc::get_metadata(&app.services, &ctx, NodeId::from_uuid(id), &namespace).await?;
    Ok(tagged(&entry))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    if_match: IfMatch,
    ApiPath((id, namespace)): ApiPath<(Uuid, String)>,
    ApiJson(doc): ApiJson<Value>,
) -> ApiResult<Tagged<Json<MetadataDocument>>> {
    let cmd = write(id, namespace, Change::Replace(doc));
    let entry = uc::write_metadata(&app.services, &ctx, cmd, precondition(&if_match)).await?;
    Ok(tagged(&entry))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    if_match: IfMatch,
    ApiPath((id, namespace)): ApiPath<(Uuid, String)>,
    ApiJson(patch): ApiJson<Value>,
) -> ApiResult<Tagged<Json<MetadataDocument>>> {
    let cmd = write(id, namespace, Change::Merge(patch));
    let entry = uc::write_metadata(&app.services, &ctx, cmd, precondition(&if_match)).await?;
    Ok(tagged(&entry))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    if_match: IfMatch,
    ApiPath((id, namespace)): ApiPath<(Uuid, String)>,
) -> ApiResult<StatusCode> {
    let cmd = DeleteMetadata {
        node: NodeId::from_uuid(id),
        namespace,
        writer: MetadataWriter::User,
    };
    uc::delete_metadata(&app.services, &ctx, cmd, precondition(&if_match)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// A write through REST: always [`MetadataWriter::User`] (decision C3).
fn write(id: Uuid, namespace: String, change: Change) -> WriteMetadata {
    WriteMetadata {
        node: NodeId::from_uuid(id),
        namespace,
        writer: MetadataWriter::User,
        change,
    }
}

/// `If-Match` against the current document: a missing document matches no condition, not even
/// `*` (RFC 9110 section 13.1.1), so any `If-Match` on it is 412.
fn precondition(
    if_match: &IfMatch,
) -> impl Fn(Option<&MetadataEntry>) -> Result<(), AppError> + Send + Sync + '_ {
    move |current| match (current, &if_match.0) {
        (Some(entry), _) => if_match.check(&etag(entry)).map_err(|e| e.0),
        (None, Some(_)) => Err(AppError::new(
            ErrorCode::PreconditionFailed,
            "the document does not exist; fetch it again",
        )),
        (None, None) => Ok(()),
    }
}

/// A document's entity tag: a hash of its node, namespace and revision (decision C5), so it
/// changes with every write and never repeats across namespaces or nodes.
/// The node's own `ETag` does not cover its documents: a response embedding them (C10's
/// `fields=metadata`) must fold their revisions into its tag.
pub(crate) fn etag(entry: &MetadataEntry) -> EntityTag {
    let mut hash = Sha256::new();
    hash.update(entry.node.as_uuid().as_bytes());
    hash.update(entry.namespace.as_str().as_bytes());
    hash.update([0]);
    hash.update(entry.revision.to_be_bytes());
    let digest = hex::encode(hash.finalize());
    EntityTag::strong(&digest[..32]).expect("hex digits are valid tag characters")
}

/// The document on the wire, with its `ETag` header.
fn tagged(entry: &MetadataEntry) -> Tagged<Json<MetadataDocument>> {
    let tag = etag(entry);
    let dto = MetadataDocument {
        namespace: entry.namespace.to_string(),
        doc: Value::Object(entry.doc.as_map().clone()),
        schema_version: entry.schema_version,
        etag: tag.to_string(),
        updated_by: entry.updated_by.to_string(),
        updated_at: entry.updated_at,
    };
    Tagged(tag, Json(dto))
}
