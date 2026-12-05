//! JSON Schema validation of metadata documents (draft 2020-12, design D-3.1). A service port,
//! outside any transaction: validation reads no tables.
//!
//! The adapter (W2-SCHEMAS) uses the `jsonschema` crate and caches compiled schemas per
//! `(tenant, namespace, version)`; the fake checks a documented subset.

use std::fmt;

use rustdrive_domain::{MetadataDoc, MetadataSchema};
use serde_json::Value;

use crate::error::{AppError, SchemaViolation};

pub trait SchemaValidator: Send + Sync + fmt::Debug {
    /// Checks that `schema` is itself a valid draft 2020-12 schema, before registration. An
    /// invalid one is 422 `schema_violation`, its pointers into the schema.
    fn check_schema(&self, schema: &Value) -> Result<(), AppError>;

    /// The ways `doc` breaks `schema`, in document order; empty when it is valid. A stored
    /// schema that no longer compiles is an internal error, never a pass.
    fn validate(
        &self,
        schema: &MetadataSchema,
        doc: &MetadataDoc,
    ) -> Result<Vec<SchemaViolation>, AppError>;
}
