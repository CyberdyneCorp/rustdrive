//! Namespaced metadata (`/v1/files/{fileId}/metadata/{namespace}`) and JSON Schemas
//! (`/v1/metadata-schemas`).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};

/// One namespace's document on a file or folder. The `ETag` header (and `etag`) changes on
/// every write; send it in `If-Match` to update without overwriting someone else's change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MetadataDocument {
    /// Two dot-separated lowercase segments, e.g. `legal.contract`.
    #[schema(example = "legal.contract")]
    pub namespace: String,
    /// A JSON object of at most 64 KiB serialized.
    #[schema(value_type = Object, example = json!({"status": "signed", "value": 12000}))]
    pub doc: Value,
    /// The version of the namespace's schema the document was validated against; absent when
    /// the namespace had no schema.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<u32>,
    pub etag: String,
    pub updated_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// `POST /v1/metadata-schemas`: register the namespace's next schema version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RegisterMetadataSchemaRequest {
    #[schema(example = "legal.contract")]
    pub namespace: String,
    /// A JSON Schema (draft 2020-12).
    #[schema(value_type = Object, example = json!({
        "type": "object",
        "required": ["status"],
        "properties": {"status": {"enum": ["draft", "signed"]}}
    }))]
    pub schema: Value,
}

/// A registered schema version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MetadataSchema {
    pub namespace: String,
    /// 1 for the first registration, increasing by one.
    pub version: u32,
    #[schema(value_type = Object)]
    pub schema: Value,
    pub created_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// The latest version of each namespace's schema, by namespace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MetadataSchemaList {
    pub schemas: Vec<MetadataSchema>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

/// `GET /v1/metadata-schemas/{namespace}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct GetMetadataSchemaQuery {
    /// A specific version; the latest by default.
    pub version: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn documents_use_camel_case_and_omit_a_missing_schema_version() {
        let doc = MetadataDocument {
            namespace: "legal.contract".into(),
            doc: json!({"status": "signed"}),
            schema_version: None,
            etag: "\"r1\"".into(),
            updated_by: "alice".into(),
            updated_at: OffsetDateTime::UNIX_EPOCH,
        };
        let v = serde_json::to_value(&doc).unwrap();
        assert_eq!(v["doc"]["status"], "signed");
        assert_eq!(v["updatedAt"], "1970-01-01T00:00:00Z");
        assert!(v.get("schemaVersion").is_none());
        assert_eq!(serde_json::from_value::<MetadataDocument>(v).unwrap(), doc);
    }
}
