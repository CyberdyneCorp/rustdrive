//! Task 2.4: the example schema of `docs/api/metadata-schemas.md` is a valid schema for the
//! real validator, the example document passes it (and its version 2), and the document the
//! example refuses breaks it at `/status`. The smoke script runs the same blocks against a
//! server; this test needs none.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::metadata_schemas::JsonSchemaValidator;
use rustdrive_application::ports::SchemaValidator;
use rustdrive_domain::metadata::MAX_DOC_BYTES;
use rustdrive_domain::{MetadataDoc, MetadataSchema, Namespace, SubjectId, TenantId};
use serde_json::{Value, json};
use uuid::Uuid;

const DOC: &str = include_str!("../../../docs/api/metadata-schemas.md");

/// The body of the `cat > FILE <<'EOF'` heredoc of the document's examples.
fn heredoc(file: &str) -> Value {
    let opening = format!("cat > {file} <<'EOF'");
    let body: Vec<&str> = DOC
        .lines()
        .skip_while(|line| *line != opening)
        .skip(1)
        .take_while(|line| *line != "EOF")
        .collect();
    assert!(!body.is_empty(), "no heredoc for {file} in the document");
    serde_json::from_str(&body.join("\n")).unwrap()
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

fn pointers(validator: &JsonSchemaValidator, schema: &MetadataSchema, doc: Value) -> Vec<String> {
    let doc = MetadataDoc::parse(doc, MAX_DOC_BYTES).unwrap();
    let found = validator.validate(schema, &doc).unwrap();
    found.into_iter().map(|v| v.pointer).collect()
}

#[test]
fn the_example_schema_validates_the_example_document() {
    let validator = JsonSchemaValidator::new();
    let schema = heredoc("contract.schema.json");
    validator.check_schema(&schema).unwrap();
    let document = heredoc("contract.json");

    let v1 = stored(1, schema.clone());
    assert_eq!(
        pointers(&validator, &v1, document.clone()),
        Vec::<String>::new()
    );

    // Version 2 as the example derives it: `archived` joins the allowed statuses.
    let mut v2_schema = schema;
    v2_schema["properties"]["status"]["enum"]
        .as_array_mut()
        .unwrap()
        .push(json!("archived"));
    validator.check_schema(&v2_schema).unwrap();
    let v2 = stored(2, v2_schema);
    assert_eq!(pointers(&validator, &v2, document), Vec::<String>::new());
    assert_eq!(
        pointers(&validator, &v2, json!({"status": "maybe"})),
        ["/status"]
    );
}

#[test]
fn the_remote_reference_of_the_example_is_refused() {
    let err = JsonSchemaValidator::new()
        .check_schema(&json!({"$ref": "https://example.com/contract.json"}))
        .unwrap_err();
    assert_eq!(
        err.code(),
        rustdrive_application::ErrorCode::SchemaViolation
    );
    assert!(DOC.contains(r#"echo '{"$ref": "https://example.com/contract.json"}' > remote.json"#));
}
