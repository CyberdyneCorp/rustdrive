//! Namespaced metadata (`/v1/files/{fileId}/metadata/{namespace}`) and JSON Schemas
//! (`/v1/metadata-schemas`).

use reqwest::Method;
use reqwest::header::CONTENT_TYPE;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::metadata::{
    GetMetadataSchemaQuery, MetadataDocument, MetadataSchema, MetadataSchemaList,
    RegisterMetadataSchemaRequest,
};
use serde_json::Value;
use uuid::Uuid;

use crate::client::{Client, if_match};
use crate::error::Result;
use crate::files::file_path;

/// The media type of an RFC 7396 merge patch.
const MERGE_PATCH: &str = "application/merge-patch+json";

fn metadata_path(file_id: Uuid, namespace: &str) -> Vec<String> {
    file_path(file_id, &["metadata", namespace])
}

impl Client {
    /// `GET /v1/files/{fileId}/metadata/{namespace}` (`getMetadata`).
    pub async fn get_metadata(&self, file_id: Uuid, namespace: &str) -> Result<MetadataDocument> {
        let builder = self.request(Method::GET, &metadata_path(file_id, namespace));
        self.json(builder).await
    }

    /// `PUT /v1/files/{fileId}/metadata/{namespace}` (`putMetadata`): replace the document.
    /// With `etag`, fails with 412 `precondition_failed` if it changed.
    pub async fn put_metadata(
        &self,
        file_id: Uuid,
        namespace: &str,
        doc: &Value,
        etag: Option<&str>,
    ) -> Result<MetadataDocument> {
        let builder = self
            .request(Method::PUT, &metadata_path(file_id, namespace))
            .json(doc);
        self.json(if_match(builder, etag)).await
    }

    /// `PATCH /v1/files/{fileId}/metadata/{namespace}` (`patchMetadata`): merge an RFC 7396
    /// patch (`null` removes a member).
    pub async fn patch_metadata(
        &self,
        file_id: Uuid,
        namespace: &str,
        patch: &Value,
        etag: Option<&str>,
    ) -> Result<MetadataDocument> {
        let builder = self
            .request(Method::PATCH, &metadata_path(file_id, namespace))
            .header(CONTENT_TYPE, MERGE_PATCH)
            .body(patch.to_string());
        self.json(if_match(builder, etag)).await
    }

    /// `DELETE /v1/files/{fileId}/metadata/{namespace}` (`deleteMetadata`).
    pub async fn delete_metadata(
        &self,
        file_id: Uuid,
        namespace: &str,
        etag: Option<&str>,
    ) -> Result<()> {
        let builder = self.request(Method::DELETE, &metadata_path(file_id, namespace));
        self.empty(if_match(builder, etag)).await.map(drop)
    }

    /// `POST /v1/metadata-schemas` (`registerMetadataSchema`): the namespace's next schema
    /// version. Needs `rustdrive:admin` and `drive.admin.metadata_schemas`.
    pub async fn register_metadata_schema(
        &self,
        request: &RegisterMetadataSchemaRequest,
    ) -> Result<MetadataSchema> {
        let builder = self
            .request(Method::POST, &["v1", "metadata-schemas"])
            .json(request);
        self.json(builder).await
    }

    /// `GET /v1/metadata-schemas` (`listMetadataSchemas`): the latest schema per namespace.
    pub async fn list_metadata_schemas(&self, query: &PageQuery) -> Result<MetadataSchemaList> {
        let builder = self
            .request(Method::GET, &["v1", "metadata-schemas"])
            .query(query);
        self.json(builder).await
    }

    /// `GET /v1/metadata-schemas/{namespace}` (`getMetadataSchema`): the latest version, or
    /// `version`.
    pub async fn get_metadata_schema(
        &self,
        namespace: &str,
        version: Option<u32>,
    ) -> Result<MetadataSchema> {
        let builder = self
            .request(Method::GET, &["v1", "metadata-schemas", namespace])
            .query(&GetMetadataSchemaQuery { version });
        self.json(builder).await
    }
}
