//! JSON Schema validation of metadata documents: the [`SchemaValidator`] adapter.
//!
//! [`SchemaValidator`]: crate::ports::SchemaValidator

mod validator;

pub use validator::{DRAFT_2020_12, JsonSchemaValidator, MAX_VIOLATIONS};
