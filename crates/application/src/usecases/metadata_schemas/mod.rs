//! JSON Schema registration per namespace (W2-SCHEMAS, tasks 2.1 to 2.3).
//!
//! - Registering needs scope `rustdrive:admin` and the `drive.admin.metadata_schemas`
//!   permission (decision C13; 403 otherwise, recorded as `authz.denied`). Each registration is
//!   the namespace's next version; versions are never changed or deleted.
//! - Any member of the tenant with scope `rustdrive:read` reads schemas: the web app builds its
//!   forms from them.
//! - `system.*` namespaces take no schema: Rustdrive's own writes there are not the tenant's to
//!   constrain. `hook.*` namespaces do, and their upload hooks are validated like users.
//! - [`validate_document`] is what a metadata write calls: the latest version decides, and the
//!   document records that version. Registering a new version never touches stored documents.

#[cfg(test)]
mod tests;

use rustdrive_domain::metadata::MAX_SCHEMA_BYTES;
use rustdrive_domain::{
    EventKind, MetadataDoc, MetadataSchema, Namespace, NewEvent, Permission, Scope, TenantId,
};
use serde_json::Value;

use crate::context::RequestContext;
use crate::error::{AppError, ErrorCode};
use crate::ports::page::{Page, PageRequest};
use crate::uow::Tx;
use crate::usecases::{Services, access};

/// The prefix of the namespaces Rustdrive writes itself (`system.labels`, `system.*`).
const SYSTEM_PREFIX: &str = "system";

/// Registers `schema` as `namespace`'s next version (1 for the first).
///
/// The schema is at most [`MAX_SCHEMA_BYTES`] serialized (413 `payload_too_large`) and must be
/// a valid draft 2020-12 schema whose references stay inside it (422 `schema_violation`, its
/// pointers into the schema). `system.*` namespaces take no schema (400): `system.labels` holds
/// no documents, and the others are written by Rustdrive alone.
pub async fn register_schema(
    s: &Services,
    ctx: &RequestContext,
    namespace: &str,
    schema: Value,
) -> Result<MetadataSchema, AppError> {
    ctx.require_scope(Scope::Admin)?;
    access::require_permission(s, ctx, Permission::AdminMetadataSchemas).await?;
    let namespace = Namespace::parse(namespace)?;
    if namespace.prefix() == SYSTEM_PREFIX {
        return Err(AppError::invalid(
            "system namespaces are written by Rustdrive alone, so they take no schema",
        ));
    }
    if serialized_size(&schema) > MAX_SCHEMA_BYTES {
        return Err(AppError::new(
            ErrorCode::PayloadTooLarge,
            format!("a schema is at most {MAX_SCHEMA_BYTES} bytes serialized"),
        ));
    }
    s.schemas.check_schema(&schema)?;
    let mut tx = s.uow.begin().await?;
    let stored = tx
        .metadata_schemas()
        .register(ctx.tenant, &namespace, &schema, &ctx.subject, s.clock.now())
        .await?;
    let event = NewEvent::new(
        ctx.tenant,
        EventKind::MetadataSchemaRegistered,
        Some(ctx.subject.clone()),
    )
    .field("namespace", stored.namespace.as_str())
    .field("version", stored.version);
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok(stored)
}

/// The latest schema of each namespace, by namespace.
pub async fn list_schemas(
    s: &Services,
    ctx: &RequestContext,
    page: &PageRequest,
) -> Result<Page<MetadataSchema>, AppError> {
    ctx.require_scope(Scope::Read)?;
    let mut tx = s.uow.begin().await?;
    tx.metadata_schemas().list_latest(ctx.tenant, page).await
}

/// `namespace`'s schema: `version`, or the latest. 404 when there is none.
pub async fn get_schema(
    s: &Services,
    ctx: &RequestContext,
    namespace: &str,
    version: Option<u32>,
) -> Result<MetadataSchema, AppError> {
    ctx.require_scope(Scope::Read)?;
    let namespace = Namespace::parse(namespace)?;
    let mut tx = s.uow.begin().await?;
    let repo = tx.metadata_schemas();
    let found = match version {
        Some(version) => repo.get(ctx.tenant, &namespace, version).await?,
        None => repo.latest(ctx.tenant, &namespace).await?,
    };
    found.ok_or_else(AppError::not_found)
}

/// Validates `doc` against `namespace`'s latest schema inside the writing transaction `tx`,
/// and returns the version to record with the document: `None` when the namespace has no
/// schema. A document that breaks the schema is 422 `schema_violation` listing each violation's
/// JSON Pointer, and nothing is written.
///
/// A merge patch passes the merged document, never the patch.
pub async fn validate_document(
    s: &Services,
    tx: &mut dyn Tx,
    tenant: TenantId,
    namespace: &Namespace,
    doc: &MetadataDoc,
) -> Result<Option<u32>, AppError> {
    let Some(schema) = tx.metadata_schemas().latest(tenant, namespace).await? else {
        return Ok(None);
    };
    let violations = s.schemas.validate(&schema, doc)?;
    if violations.is_empty() {
        Ok(Some(schema.version))
    } else {
        Err(AppError::schema_violation(violations))
    }
}

/// Compact serialized size, which the limit applies to.
fn serialized_size(schema: &Value) -> usize {
    serde_json::to_vec(schema).map_or(usize::MAX, |bytes| bytes.len())
}
