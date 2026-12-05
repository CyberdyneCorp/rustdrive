//! JSON Schema validation of metadata documents (draft 2020-12, design D-3.1). A service port,
//! outside any transaction: validation reads no tables.
//!
//! The adapter (W2-SCHEMAS) uses the `jsonschema` crate and caches compiled schemas per
//! `(tenant, namespace, version)`; the fake checks a documented subset.
//!
//! Registered schemas come from tenant admins and are untrusted input:
//!
//! - A schema is at most [`MAX_SCHEMA_BYTES`] serialized; the registration use case refuses a
//!   larger one with 413 `payload_too_large` before [`SchemaValidator::check_schema`].
//! - A `$ref` resolves only inside the schema itself (`#`, `#/$defs/...`). A remote reference
//!   (`http:`, `https:`, `file:` or any other URI) is never retrieved: `check_schema` rejects it
//!   with 422 `schema_violation`, so no schema can make the server fetch a URL. The workspace
//!   builds `jsonschema` without its retrieval features, so the adapter could not fetch one
//!   even by mistake.
//!
//! [`MAX_SCHEMA_BYTES`]: rustdrive_domain::metadata::MAX_SCHEMA_BYTES

use std::fmt;

use rustdrive_domain::{MetadataDoc, MetadataSchema};
use serde_json::Value;

use crate::error::{AppError, SchemaViolation};

pub trait SchemaValidator: Send + Sync + fmt::Debug {
    /// Checks that `schema` is itself a valid draft 2020-12 schema with no remote `$ref`,
    /// before registration. An invalid one is 422 `schema_violation`, its pointers into the
    /// schema.
    fn check_schema(&self, schema: &Value) -> Result<(), AppError>;

    /// The ways `doc` breaks `schema`, in document order; empty when it is valid. A stored
    /// schema that no longer compiles is an internal error, never a pass.
    fn validate(
        &self,
        schema: &MetadataSchema,
        doc: &MetadataDoc,
    ) -> Result<Vec<SchemaViolation>, AppError>;
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    /// The `jsonschema` build the workspace pins cannot retrieve remote references: a schema
    /// pointing at an internal URL fails to compile instead of being fetched, while a local
    /// `$ref` still works.
    #[test]
    fn remote_refs_are_never_retrieved() {
        for uri in [
            "http://169.254.169.254/latest/meta-data",
            "https://example.com/schema.json",
            "file:///etc/passwd",
        ] {
            let schema = json!({"$ref": uri});
            assert!(jsonschema::draft202012::new(&schema).is_err(), "{uri}");
        }
        let local = json!({
            "$defs": {"status": {"enum": ["draft", "signed"]}},
            "properties": {"status": {"$ref": "#/$defs/status"}}
        });
        let validator = jsonschema::draft202012::new(&local).unwrap();
        assert!(validator.is_valid(&json!({"status": "signed"})));
        assert!(!validator.is_valid(&json!({"status": "lost"})));
    }
}
