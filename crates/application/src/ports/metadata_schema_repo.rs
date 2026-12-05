//! Registered JSON Schemas (`metadata_schemas`). Reached through
//! [`crate::uow::Tx::metadata_schemas`].
//!
//! Every registration adds a version; versions are never changed or deleted, so a document
//! keeps naming the version it was validated against.

use async_trait::async_trait;
use rustdrive_domain::{MetadataSchema, Namespace, SubjectId, TenantId, Timestamp};
use serde_json::Value;

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

#[async_trait]
pub trait MetadataSchemaRepo: Send {
    /// Stores `schema` as the namespace's next version (1 for the first) and returns it. Two
    /// concurrent registrations get distinct versions or one fails with `conflict`.
    async fn register(
        &mut self,
        tenant: TenantId,
        namespace: &Namespace,
        schema: &Value,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<MetadataSchema, AppError>;

    /// The namespace's highest version: what new writes are validated against.
    async fn latest(
        &mut self,
        tenant: TenantId,
        namespace: &Namespace,
    ) -> Result<Option<MetadataSchema>, AppError>;

    /// One version of the namespace's schema.
    async fn get(
        &mut self,
        tenant: TenantId,
        namespace: &Namespace,
        version: u32,
    ) -> Result<Option<MetadataSchema>, AppError>;

    /// The latest version of every namespace with a schema, by namespace.
    async fn list_latest(
        &mut self,
        tenant: TenantId,
        page: &PageRequest,
    ) -> Result<Page<MetadataSchema>, AppError>;
}
