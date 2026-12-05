//! A JSON Schema validator for tests that understands a small subset of draft 2020-12: `type`
//! (one name or a list), `enum`, `const`, `required`, `properties`,
//! `additionalProperties: false` and `items`. Other keywords are ignored, so a document the
//! real validator rejects may pass here; use-case tests only rely on the subset.

use rustdrive_domain::{MetadataDoc, MetadataSchema};
use serde_json::{Map, Value};

use crate::error::{AppError, SchemaViolation};
use crate::ports::SchemaValidator;

const TYPES: [&str; 7] = [
    "null", "boolean", "object", "array", "number", "integer", "string",
];

#[derive(Debug, Default)]
pub struct FakeSchemaValidator;

impl SchemaValidator for FakeSchemaValidator {
    /// A schema is an object or a boolean, and every `type` names JSON types.
    fn check_schema(&self, schema: &Value) -> Result<(), AppError> {
        let mut out = Vec::new();
        check_schema_at(schema, "", &mut out);
        if out.is_empty() {
            Ok(())
        } else {
            Err(AppError::schema_violation(out))
        }
    }

    fn validate(
        &self,
        schema: &MetadataSchema,
        doc: &MetadataDoc,
    ) -> Result<Vec<SchemaViolation>, AppError> {
        let mut out = Vec::new();
        validate_at(
            &schema.schema,
            &Value::Object(doc.as_map().clone()),
            "",
            &mut out,
        );
        Ok(out)
    }
}

fn violation(pointer: &str, message: impl Into<String>) -> SchemaViolation {
    SchemaViolation {
        pointer: pointer.to_owned(),
        message: message.into(),
    }
}

/// `pointer` extended by one RFC 6901 reference token.
fn child(pointer: &str, token: &str) -> String {
    format!("{pointer}/{}", token.replace('~', "~0").replace('/', "~1"))
}

fn check_schema_at(schema: &Value, pointer: &str, out: &mut Vec<SchemaViolation>) {
    let Value::Object(map) = schema else {
        if !schema.is_boolean() {
            out.push(violation(pointer, "a schema is an object or a boolean"));
        }
        return;
    };
    if let Some(ty) = map.get("type")
        && !type_names(ty).is_some_and(|names| names.iter().all(|n| TYPES.contains(n)))
    {
        out.push(violation(&child(pointer, "type"), "unknown type"));
    }
    if let Some(Value::Object(properties)) = map.get("properties") {
        let at = child(pointer, "properties");
        for (name, sub) in properties {
            check_schema_at(sub, &child(&at, name), out);
        }
    }
}

fn type_names(ty: &Value) -> Option<Vec<&str>> {
    match ty {
        Value::String(name) => Some(vec![name.as_str()]),
        Value::Array(names) => names.iter().map(Value::as_str).collect(),
        _ => None,
    }
}

fn validate_at(schema: &Value, value: &Value, pointer: &str, out: &mut Vec<SchemaViolation>) {
    let Value::Object(schema) = schema else {
        if schema == &Value::Bool(false) {
            out.push(violation(pointer, "no value is allowed here"));
        }
        return;
    };
    if let Some(message) = scalar_violation(schema, value) {
        out.push(violation(pointer, message));
        return;
    }
    match value {
        Value::Object(members) => validate_members(schema, members, pointer, out),
        Value::Array(items) => validate_items(schema, items, pointer, out),
        _ => {}
    }
}

/// `type`, `enum` and `const`.
fn scalar_violation(schema: &Map<String, Value>, value: &Value) -> Option<String> {
    if let Some(names) = schema.get("type").and_then(type_names)
        && !names.iter().any(|n| has_type(value, n))
    {
        return Some(format!("expected {}", names.join(" or ")));
    }
    if let Some(Value::Array(allowed)) = schema.get("enum")
        && !allowed.contains(value)
    {
        return Some("not one of the allowed values".into());
    }
    if let Some(expected) = schema.get("const")
        && expected != value
    {
        return Some("not the required value".into());
    }
    None
}

fn has_type(value: &Value, name: &str) -> bool {
    match name {
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        "number" => value.is_number(),
        "integer" => value.is_i64() || value.is_u64(),
        "string" => value.is_string(),
        _ => false,
    }
}

fn validate_members(
    schema: &Map<String, Value>,
    members: &Map<String, Value>,
    pointer: &str,
    out: &mut Vec<SchemaViolation>,
) {
    let required = schema.get("required").and_then(Value::as_array);
    for name in required.into_iter().flatten().filter_map(Value::as_str) {
        if !members.contains_key(name) {
            out.push(violation(&child(pointer, name), "is required"));
        }
    }
    let properties = schema.get("properties").and_then(Value::as_object);
    let closed = schema.get("additionalProperties") == Some(&Value::Bool(false));
    for (name, value) in members {
        let at = child(pointer, name);
        match properties.and_then(|p| p.get(name)) {
            Some(sub) => validate_at(sub, value, &at, out),
            None if closed => out.push(violation(&at, "is not allowed")),
            None => {}
        }
    }
}

fn validate_items(
    schema: &Map<String, Value>,
    items: &[Value],
    pointer: &str,
    out: &mut Vec<SchemaViolation>,
) {
    let Some(item_schema) = schema.get("items") else {
        return;
    };
    for (index, item) in items.iter().enumerate() {
        validate_at(item_schema, item, &child(pointer, &index.to_string()), out);
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::metadata::MAX_DOC_BYTES;
    use rustdrive_domain::{Namespace, SubjectId, TenantId};
    use serde_json::json;
    use uuid::Uuid;

    use super::*;
    use crate::error::{ErrorCode, ProblemExtra};

    fn contract_schema() -> MetadataSchema {
        MetadataSchema {
            tenant: TenantId::from_uuid(Uuid::from_u128(1)),
            namespace: Namespace::parse("legal.contract").unwrap(),
            version: 1,
            schema: json!({
                "type": "object",
                "required": ["status"],
                "additionalProperties": false,
                "properties": {
                    "status": {"enum": ["draft", "signed"]},
                    "value": {"type": "number"},
                    "parties": {"type": "array", "items": {"type": "string"}},
                    "a/b": {"const": 1}
                }
            }),
            created_by: SubjectId::new("root"),
            created_at: time::OffsetDateTime::UNIX_EPOCH,
        }
    }

    /// The violations' pointers, sorted (member order depends on `serde_json`'s features).
    fn violations(doc: Value) -> Vec<String> {
        let doc = MetadataDoc::parse(doc, MAX_DOC_BYTES).unwrap();
        let mut pointers: Vec<String> = FakeSchemaValidator
            .validate(&contract_schema(), &doc)
            .unwrap()
            .into_iter()
            .map(|v| v.pointer)
            .collect();
        pointers.sort();
        pointers
    }

    #[test]
    fn a_valid_document_has_no_violations() {
        let doc = json!({"status": "signed", "value": 12, "parties": ["Acme"], "a/b": 1});
        assert_eq!(violations(doc), Vec::<String>::new());
    }

    #[test]
    fn each_violation_names_its_pointer() {
        assert_eq!(violations(json!({"status": "maybe"})), ["/status"]);
        assert_eq!(violations(json!({"value": 1})), ["/status"]);
        assert_eq!(
            violations(
                json!({"status": "draft", "value": "x", "parties": ["a", 2], "extra": 1, "a/b": 2})
            ),
            ["/a~1b", "/extra", "/parties/1", "/value"]
        );
    }

    #[test]
    fn invalid_schemas_are_rejected_with_pointers_into_them() {
        assert!(
            FakeSchemaValidator
                .check_schema(&json!({"type": "object"}))
                .is_ok()
        );
        assert!(FakeSchemaValidator.check_schema(&json!(true)).is_ok());
        let err = FakeSchemaValidator
            .check_schema(&json!({"properties": {"x": {"type": "text"}}}))
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::SchemaViolation);
        let Some(ProblemExtra::Violations(found)) = err.extra() else {
            panic!("{err:?}");
        };
        assert_eq!(found[0].pointer, "/properties/x/type");
        assert!(FakeSchemaValidator.check_schema(&json!("x")).is_err());
    }
}
