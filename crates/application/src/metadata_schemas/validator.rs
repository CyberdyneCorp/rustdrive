//! [`JsonSchemaValidator`]: the [`SchemaValidator`] adapter over the `jsonschema` crate
//! (draft 2020-12, design D-3.1).
//!
//! Registered schemas are untrusted tenant input, so the validator:
//!
//! - refuses a `$ref`, `$dynamicRef` or `$recursiveRef` that does not start with `#` (a
//!   reference outside the schema itself) and a `$schema` other than draft 2020-12, in any
//!   subschema, with 422 `schema_violation` pointing into the schema, before compiling it. The
//!   workspace builds `jsonschema` without its retrieval features besides, so no schema can make
//!   the server fetch a URL;
//! - compiles `pattern` and `patternProperties` with the linear-time `regex` engine, so a
//!   pattern cannot backtrack without bound;
//! - asserts `format` (a `"format": "date"` member must hold a date), as forms expect;
//! - reports at most [`MAX_VIOLATIONS`] violations per document, with the offending values
//!   masked, so a 422 stays small.
//!
//! Compiled schemas are cached per `(tenant, namespace, version)`: a version is never changed
//! once registered, so an entry never goes stale.

use std::sync::Arc;
use std::time::Duration;

use jsonschema::{PatternOptions, ValidationError, Validator};
use moka::sync::Cache;
use rustdrive_domain::{MetadataDoc, MetadataSchema, Namespace, TenantId};
use serde_json::{Map, Value};

use crate::error::{AppError, SchemaViolation};
use crate::ports::SchemaValidator;

/// The only `$schema` a registered schema may declare.
pub const DRAFT_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";

/// Violations reported per document; the rest are dropped.
pub const MAX_VIOLATIONS: usize = 100;

/// Compiled schemas kept per process before the least recently used are evicted.
const CACHE_ENTRIES: u64 = 1_000;
/// A compiled schema unused this long is dropped.
const CACHE_IDLE: Duration = Duration::from_hours(1);

/// Keywords whose value is data, not a subschema: a `$ref` inside them is not a reference.
const DATA_KEYWORDS: [&str; 4] = ["const", "enum", "default", "examples"];
/// Keywords mapping names to subschemas: their member names are names, never keywords, so a
/// property called `default` is a subschema like any other.
const SCHEMA_MAPS: [&str; 5] = [
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
];
/// Keywords that reference another schema by URI.
const REFERENCE_KEYWORDS: [&str; 3] = ["$ref", "$dynamicRef", "$recursiveRef"];

type CacheKey = (TenantId, Namespace, u32);

/// Validates metadata documents with `jsonschema`, caching compiled schemas.
#[derive(Clone)]
pub struct JsonSchemaValidator {
    compiled: Cache<CacheKey, Arc<Validator>>,
}

impl std::fmt::Debug for JsonSchemaValidator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JsonSchemaValidator")
            .field("cached", &self.compiled.entry_count())
            .finish()
    }
}

impl Default for JsonSchemaValidator {
    fn default() -> Self {
        Self::new()
    }
}

impl JsonSchemaValidator {
    pub fn new() -> Self {
        Self {
            compiled: Cache::builder()
                .max_capacity(CACHE_ENTRIES)
                .time_to_idle(CACHE_IDLE)
                .build(),
        }
    }

    /// The compiled form of `schema`, from the cache when it holds it. A stored schema that no
    /// longer compiles is an internal error: registration checked it.
    fn compiled(&self, schema: &MetadataSchema) -> Result<Arc<Validator>, AppError> {
        let key = (schema.tenant, schema.namespace.clone(), schema.version);
        self.compiled
            .try_get_with(key, || compile(&schema.schema).map(Arc::new))
            .map_err(|err| {
                AppError::internal(format!(
                    "stored schema {}@{} does not compile: {err}",
                    schema.namespace, schema.version
                ))
            })
    }

    /// How many compiled schemas are cached (for tests).
    #[doc(hidden)]
    pub fn cached(&self) -> u64 {
        self.compiled.run_pending_tasks();
        self.compiled.entry_count()
    }
}

impl SchemaValidator for JsonSchemaValidator {
    fn check_schema(&self, schema: &Value) -> Result<(), AppError> {
        let mut out = Vec::new();
        find_foreign_references(schema, "", &mut out);
        if out.is_empty()
            && let Err(err) = compile(schema)
        {
            out.push(violation(&err));
        }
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
        let validator = self.compiled(schema)?;
        let doc = Value::Object(doc.as_map().clone());
        Ok(validator
            .iter_errors(&doc)
            .take(MAX_VIOLATIONS)
            .map(|err| violation(&err))
            .collect())
    }
}

/// Compiles a draft 2020-12 schema; the build also checks it against the meta-schema.
fn compile(schema: &Value) -> Result<Validator, ValidationError<'static>> {
    jsonschema::draft202012::options()
        .should_validate_formats(true)
        .with_pattern_options(PatternOptions::regex())
        .build(schema)
}

fn violation(err: &ValidationError<'_>) -> SchemaViolation {
    SchemaViolation {
        pointer: err.instance_path().to_string(),
        message: err.masked().to_string(),
    }
}

/// A declared `$schema` must be draft 2020-12, in the root and in every embedded resource: the
/// dialect is not the schema author's choice.
fn check_dialect(map: &Map<String, Value>, pointer: &str, out: &mut Vec<SchemaViolation>) {
    match map.get("$schema") {
        None => {}
        Some(Value::String(uri)) if uri.trim_end_matches('#') == DRAFT_2020_12 => {}
        Some(_) => out.push(SchemaViolation {
            pointer: child(pointer, "$schema"),
            message: format!("only JSON Schema draft 2020-12 ({DRAFT_2020_12}) is supported"),
        }),
    }
}

/// Every other dialect and every reference naming a URI outside the schema itself, below
/// `schema`. Data keywords are skipped only where they are keywords.
fn find_foreign_references(schema: &Value, pointer: &str, out: &mut Vec<SchemaViolation>) {
    match schema {
        Value::Object(map) => check_keywords(map, pointer, out),
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                find_foreign_references(item, &child(pointer, &index.to_string()), out);
            }
        }
        _ => {}
    }
}

/// [`find_foreign_references`] for an object whose members are keywords.
fn check_keywords(map: &Map<String, Value>, pointer: &str, out: &mut Vec<SchemaViolation>) {
    check_dialect(map, pointer, out);
    for (key, value) in map {
        let at = child(pointer, key);
        if is_remote_reference(key, value) {
            out.push(SchemaViolation {
                pointer: at,
                message: "only references inside the schema (starting with #) are allowed".into(),
            });
        } else if SCHEMA_MAPS.contains(&key.as_str()) {
            check_schema_map(value, &at, out);
        } else if !DATA_KEYWORDS.contains(&key.as_str()) {
            find_foreign_references(value, &at, out);
        }
    }
}

/// [`find_foreign_references`] for a name-to-subschema map such as `properties`.
fn check_schema_map(value: &Value, pointer: &str, out: &mut Vec<SchemaViolation>) {
    let Value::Object(map) = value else {
        return find_foreign_references(value, pointer, out);
    };
    for (name, subschema) in map {
        find_foreign_references(subschema, &child(pointer, name), out);
    }
}

fn is_remote_reference(key: &str, value: &Value) -> bool {
    REFERENCE_KEYWORDS.contains(&key) && value.as_str().is_some_and(|uri| !uri.starts_with('#'))
}

/// `pointer` extended by one RFC 6901 reference token.
fn child(pointer: &str, token: &str) -> String {
    format!("{pointer}/{}", token.replace('~', "~0").replace('/', "~1"))
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::SubjectId;
    use rustdrive_domain::metadata::MAX_DOC_BYTES;
    use serde_json::json;
    use uuid::Uuid;

    use super::*;
    use crate::error::{ErrorCode, ProblemExtra};

    fn contract_schema() -> Value {
        json!({
            "$schema": DRAFT_2020_12,
            "type": "object",
            "required": ["status"],
            "additionalProperties": false,
            "$defs": {"party": {"type": "string", "minLength": 1}},
            "properties": {
                "status": {"enum": ["draft", "signed"]},
                "signed_at": {"type": "string", "format": "date"},
                "value": {"type": "number", "minimum": 0},
                "parties": {"type": "array", "items": {"$ref": "#/$defs/party"}},
                "code": {"type": "string", "pattern": "^[A-Z]{2}-[0-9]+$"}
            }
        })
    }

    fn stored(version: u32, schema: Value) -> MetadataSchema {
        MetadataSchema {
            tenant: TenantId::from_uuid(Uuid::from_u128(1)),
            namespace: Namespace::parse("legal.contract").unwrap(),
            version,
            schema,
            created_by: SubjectId::new("root"),
            created_at: time::OffsetDateTime::UNIX_EPOCH,
        }
    }

    fn doc(value: Value) -> MetadataDoc {
        MetadataDoc::parse(value, MAX_DOC_BYTES).unwrap()
    }

    /// The pointers of `doc`'s violations of the contract schema, sorted.
    fn pointers(validator: &JsonSchemaValidator, value: Value) -> Vec<String> {
        let schema = stored(1, contract_schema());
        let mut found: Vec<String> = validator
            .validate(&schema, &doc(value))
            .unwrap()
            .into_iter()
            .map(|v| v.pointer)
            .collect();
        found.sort();
        found
    }

    fn schema_violations(schema: &Value) -> Vec<SchemaViolation> {
        let err = JsonSchemaValidator::new().check_schema(schema).unwrap_err();
        assert_eq!(err.code(), ErrorCode::SchemaViolation);
        let Some(ProblemExtra::Violations(found)) = err.extra() else {
            panic!("{err:?}");
        };
        found.clone()
    }

    #[test]
    fn a_valid_document_has_no_violations() {
        let v = JsonSchemaValidator::new();
        let good = json!({
            "status": "signed",
            "signed_at": "2026-12-01",
            "value": 12000,
            "parties": ["Acme", "Globex"],
            "code": "PT-42"
        });
        assert_eq!(pointers(&v, good), Vec::<String>::new());
    }

    #[test]
    fn each_violation_names_its_json_pointer() {
        let v = JsonSchemaValidator::new();
        assert_eq!(pointers(&v, json!({"status": "maybe"})), ["/status"]);
        assert_eq!(pointers(&v, json!({"value": 1})), [""]);
        let bad = json!({
            "status": "draft",
            "signed_at": "yesterday",
            "value": -1,
            "parties": ["Acme", ""],
            "code": "pt-42",
            "extra": true
        });
        assert_eq!(
            pointers(&v, bad),
            ["", "/code", "/parties/1", "/signed_at", "/value"]
        );
    }

    #[test]
    fn messages_do_not_echo_the_offending_values() {
        let v = JsonSchemaValidator::new();
        let secret = "s3cret-value";
        let found = v
            .validate(
                &stored(1, contract_schema()),
                &doc(json!({"status": secret})),
            )
            .unwrap();
        assert_eq!(found.len(), 1);
        assert!(!found[0].message.contains(secret), "{}", found[0].message);
    }

    #[test]
    fn violations_are_capped() {
        let schema = stored(1, json!({"additionalProperties": {"type": "string"}}));
        let many: Map<String, Value> = (0..500).map(|i| (format!("k{i}"), json!(i))).collect();
        let found = JsonSchemaValidator::new()
            .validate(&schema, &doc(Value::Object(many)))
            .unwrap();
        assert_eq!(found.len(), MAX_VIOLATIONS);
    }

    #[test]
    fn compiled_schemas_are_cached_per_tenant_namespace_and_version() {
        let v = JsonSchemaValidator::new();
        let d = doc(json!({"status": "draft"}));
        let v1 = stored(1, contract_schema());
        let v2 = stored(2, json!({"properties": {"status": {"const": "signed"}}}));
        assert_eq!(v.validate(&v1, &d).unwrap(), []);
        assert_eq!(v.validate(&v1, &d).unwrap(), []);
        assert_eq!(v.cached(), 1);
        // A new version is compiled on its own: v1's compiled form is not reused for it.
        assert_eq!(v.validate(&v2, &d).unwrap().len(), 1);
        let mut other_tenant = v1.clone();
        other_tenant.tenant = TenantId::from_uuid(Uuid::from_u128(2));
        other_tenant.schema = json!({"required": ["missing"]});
        assert_eq!(v.validate(&other_tenant, &d).unwrap().len(), 1);
        assert_eq!(v.cached(), 3);
    }

    #[test]
    fn a_stored_schema_that_does_not_compile_is_an_internal_error() {
        let broken = stored(1, json!({"type": 12}));
        let err = JsonSchemaValidator::new()
            .validate(&broken, &doc(json!({})))
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Internal);
    }

    #[test]
    fn valid_schemas_are_accepted() {
        let v = JsonSchemaValidator::new();
        for schema in [
            contract_schema(),
            json!({}),
            json!(true),
            json!({"type": "object"}),
        ] {
            assert!(v.check_schema(&schema).is_ok(), "{schema}");
        }
        // `$ref` inside data keywords is data, not a reference.
        let data = json!({"const": {"$ref": "https://example.com/x"}});
        assert!(v.check_schema(&data).is_ok());
    }

    #[test]
    fn invalid_schemas_are_rejected_with_pointers_into_them() {
        let found = schema_violations(&json!({"properties": {"x": {"type": "text"}}}));
        assert_eq!(found[0].pointer, "/properties/x/type");
        let found = schema_violations(&json!({"minLength": -1}));
        assert_eq!(found[0].pointer, "/minLength");
        assert_eq!(schema_violations(&json!("x")).len(), 1);
    }

    #[test]
    fn remote_references_are_rejected_before_compiling() {
        let schema = json!({
            "properties": {
                "a": {"$ref": "https://example.com/a.json"},
                "b": {"items": [{"$dynamicRef": "file:///etc/passwd"}]},
                "c": {"$ref": "other.json#/x"},
                "d": {"$ref": "#/$defs/d"}
            },
            "$defs": {"d": {"type": "string"}}
        });
        let mut found: Vec<String> = schema_violations(&schema)
            .into_iter()
            .map(|v| v.pointer)
            .collect();
        found.sort();
        assert_eq!(
            found,
            [
                "/properties/a/$ref",
                "/properties/b/items/0/$dynamicRef",
                "/properties/c/$ref"
            ]
        );
    }

    #[test]
    fn property_names_are_not_data_keywords() {
        // A property named like a data keyword is a subschema: its references are checked.
        let schema = json!({
            "properties": {
                "default": {"$ref": "https://169.254.169.254/"},
                "enum": {"items": {"$ref": "file:///etc/passwd"}}
            },
            "$defs": {"const": {"$dynamicRef": "https://example.com/x"}},
            "patternProperties": {"^examples$": {"$ref": "other.json"}},
            "dependentSchemas": {"default": {"$ref": "https://example.com/y"}}
        });
        let mut found: Vec<String> = schema_violations(&schema)
            .into_iter()
            .map(|v| v.pointer)
            .collect();
        found.sort();
        assert_eq!(
            found,
            [
                "/$defs/const/$dynamicRef",
                "/dependentSchemas/default/$ref",
                "/patternProperties/^examples$/$ref",
                "/properties/default/$ref",
                "/properties/enum/items/$ref"
            ]
        );
        // The keyword itself is still data, inside a property or not.
        let data = json!({"properties": {"x": {"default": {"$ref": "https://example.com/z"}}}});
        assert!(JsonSchemaValidator::new().check_schema(&data).is_ok());
    }

    #[test]
    fn embedded_resources_cannot_change_the_dialect() {
        let schema = json!({
            "$defs": {
                "old": {
                    "$id": "https://example.com/old",
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "type": "string"
                }
            },
            "properties": {"$schema": {"type": "string"}}
        });
        let found = schema_violations(&schema);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].pointer, "/$defs/old/$schema");
    }

    #[test]
    fn other_dialects_are_rejected() {
        let found =
            schema_violations(&json!({"$schema": "http://json-schema.org/draft-07/schema#"}));
        assert_eq!(found[0].pointer, "/$schema");
        let hashed = json!({"$schema": format!("{DRAFT_2020_12}#")});
        assert!(JsonSchemaValidator::new().check_schema(&hashed).is_ok());
    }

    #[test]
    fn patterns_use_the_linear_time_engine() {
        // Look-around needs a backtracking engine: the linear-time one refuses it.
        let found = schema_violations(&json!({"pattern": "^(?=a)a$"}));
        assert_eq!(found[0].pointer, "/pattern");
        // A pattern that backtracks exponentially elsewhere runs in linear time here.
        let schema = stored(1, json!({"properties": {"x": {"pattern": "^(a+)+$"}}}));
        let attack = format!("{}!", "a".repeat(50_000));
        let found = JsonSchemaValidator::new()
            .validate(&schema, &doc(json!({ "x": attack })))
            .unwrap();
        assert_eq!(found.len(), 1);
    }
}
