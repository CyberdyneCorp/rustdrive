//! Anchored annotations on files (`/v1/files/{fileId}/annotations`).

use reqwest::Method;
use rustdrive_api_types::annotations::{
    Annotation, AnnotationList, CreateAnnotationRequest, ListAnnotationsQuery,
    UpdateAnnotationRequest,
};
use uuid::Uuid;

use crate::client::Client;
use crate::error::Result;
use crate::files::file_path;

fn annotation_path(file_id: Uuid, annotation_id: Uuid) -> Vec<String> {
    file_path(file_id, &["annotations", &annotation_id.to_string()])
}

impl Client {
    /// `GET /v1/files/{fileId}/annotations` (`listAnnotations`): oldest first.
    pub async fn list_annotations(
        &self,
        file_id: Uuid,
        query: &ListAnnotationsQuery,
    ) -> Result<AnnotationList> {
        let builder = self
            .request(Method::GET, &file_path(file_id, &["annotations"]))
            .query(query);
        self.json(builder).await
    }

    /// `POST /v1/files/{fileId}/annotations` (`createAnnotation`): on the current version; a
    /// bad anchor is 422 `invalid_anchor`.
    pub async fn create_annotation(
        &self,
        file_id: Uuid,
        request: &CreateAnnotationRequest,
    ) -> Result<Annotation> {
        let builder = self
            .request(Method::POST, &file_path(file_id, &["annotations"]))
            .json(request);
        self.json(builder).await
    }

    /// `GET /v1/files/{fileId}/annotations/{annotationId}` (`getAnnotation`).
    pub async fn get_annotation(&self, file_id: Uuid, annotation_id: Uuid) -> Result<Annotation> {
        let builder = self.request(Method::GET, &annotation_path(file_id, annotation_id));
        self.json(builder).await
    }

    /// `PATCH /v1/files/{fileId}/annotations/{annotationId}` (`updateAnnotation`): edit the
    /// body (author), resolve or reopen.
    pub async fn update_annotation(
        &self,
        file_id: Uuid,
        annotation_id: Uuid,
        request: &UpdateAnnotationRequest,
    ) -> Result<Annotation> {
        let builder = self
            .request(Method::PATCH, &annotation_path(file_id, annotation_id))
            .json(request);
        self.json(builder).await
    }

    /// `DELETE /v1/files/{fileId}/annotations/{annotationId}` (`deleteAnnotation`).
    pub async fn delete_annotation(&self, file_id: Uuid, annotation_id: Uuid) -> Result<()> {
        let builder = self.request(Method::DELETE, &annotation_path(file_id, annotation_id));
        self.empty(builder).await.map(drop)
    }
}
