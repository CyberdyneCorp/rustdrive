//! `openapi/rustdrive.json` must equal the generated document. Regenerate it with
//! `RUSTDRIVE_UPDATE_OPENAPI=1 cargo test -p rustdrive-http --test openapi`.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::path::PathBuf;

fn committed_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../openapi/rustdrive.json")
}

#[test]
fn committed_document_is_current() {
    let generated = rustdrive_http::openapi_json();
    let path = committed_path();
    if std::env::var_os("RUSTDRIVE_UPDATE_OPENAPI").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &generated).unwrap();
        return;
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        committed == generated,
        "openapi/rustdrive.json is stale; regenerate it with \
         `RUSTDRIVE_UPDATE_OPENAPI=1 cargo test -p rustdrive-http --test openapi`"
    );
}

#[test]
fn document_is_openapi_3_1_with_bearer_security() {
    let doc: serde_json::Value = serde_json::from_str(&rustdrive_http::openapi_json()).unwrap();
    assert_eq!(doc["openapi"], "3.1.0");
    assert_eq!(
        doc["components"]["securitySchemes"]["bearer"]["scheme"],
        "bearer"
    );
    let operations = doc["paths"]
        .as_object()
        .unwrap()
        .values()
        .flat_map(|item| item.as_object().unwrap().values())
        .count();
    // 38 phase-1 operations; phase 2 adds 6 sharing, 3 link, 4 request, 4 public and 6 group
    // operations; phase 3 adds 4 metadata, 3 schema, 6 label, 5 annotation and 5 comment
    // operations; phase 4a adds 3 access-key and 3 bucket-alias operations, phase 4b `getMe`;
    // phase 5 adds the change stream, 7 webhook, 5 hook, 4 binding and 2 egress operations;
    // tui-console adds the 8 read-only operator operations; quotas add `getUsage`, 6 tenant
    // admin usage operations and the operator's usage snapshots; retention adds 5 policy and 6
    // legal-hold operations; thumbnails add the file's and the share link's thumbnail;
    // AI insights add three operations on a file and two for the consent.
    assert_eq!(
        operations, 157,
        "every operation of phases 1 to 6 and the operator API"
    );
    assert!(doc["components"]["schemas"]["Problem"].is_object());
}

#[test]
fn every_schema_reference_resolves() {
    let json = rustdrive_http::openapi_json();
    let doc: serde_json::Value = serde_json::from_str(&json).unwrap();
    let schemas = doc["components"]["schemas"].as_object().unwrap();
    for part in json.split("\"#/components/schemas/").skip(1) {
        let name = part.split('"').next().unwrap();
        assert!(schemas.contains_key(name), "dangling reference to {name}");
    }
}

/// Task 6.7: the filter language's catalog is exported at the root as `x-filter-fields`, one
/// entry per field of the parser's catalog, with its operators and an example.
#[test]
fn the_filter_fields_are_exported() {
    let doc = serde_json::to_value(rustdrive_http::openapi()).unwrap();
    let exported = &doc["x-filter-fields"];
    assert_eq!(exported["maxQueryChars"], 2000);
    assert_eq!(exported["maxTerms"], 20);
    let fields = exported["fields"].as_array().unwrap();
    let names: Vec<&str> = fields.iter().map(|f| f["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        [
            "name", "mime", "owner", "parent", "under", "created", "modified", "size", "label",
            "starred", "trashed", "metadata"
        ]
    );
    let metadata = &fields[11];
    assert_eq!(metadata["syntax"], "metadata.<namespace>.<key path>");
    assert_eq!(metadata["value"], "json");
    assert!(
        metadata["operators"]
            .as_array()
            .unwrap()
            .contains(&"exists".into())
    );
    assert_eq!(
        fields[8]["operators"],
        serde_json::json!([]),
        "label is a flag"
    );
    for field in fields {
        assert!(!field["example"].as_str().unwrap().is_empty(), "{field}");
    }
}
