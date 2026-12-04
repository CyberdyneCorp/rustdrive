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
    // operations.
    assert_eq!(operations, 61, "every phase-1 and phase-2 operation");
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
