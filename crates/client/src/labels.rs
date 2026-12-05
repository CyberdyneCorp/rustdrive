//! The label catalog (`/v1/labels`) and labels on files (`/v1/files/{fileId}/labels`).

use reqwest::Method;
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::labels::{CreateLabelRequest, Label, LabelList, UpdateLabelRequest};
use uuid::Uuid;

use crate::client::Client;
use crate::error::Result;
use crate::files::file_path;

fn label_path(label_id: Uuid) -> Vec<String> {
    vec!["v1".to_owned(), "labels".to_owned(), label_id.to_string()]
}

fn file_label_path(file_id: Uuid, label_id: Uuid) -> Vec<String> {
    file_path(file_id, &["labels", &label_id.to_string()])
}

impl Client {
    /// `GET /v1/labels` (`listLabels`): by name, ignoring case.
    pub async fn list_labels(&self, query: &PageQuery) -> Result<LabelList> {
        let builder = self.request(Method::GET, &["v1", "labels"]).query(query);
        self.json(builder).await
    }

    /// `POST /v1/labels` (`createLabel`): admins and members; names are unique ignoring case
    /// (409 `name_conflict`).
    pub async fn create_label(&self, request: &CreateLabelRequest) -> Result<Label> {
        let builder = self.request(Method::POST, &["v1", "labels"]).json(request);
        self.json(builder).await
    }

    /// `PATCH /v1/labels/{labelId}` (`updateLabel`): rename or recolor (admins).
    pub async fn update_label(
        &self,
        label_id: Uuid,
        request: &UpdateLabelRequest,
    ) -> Result<Label> {
        let builder = self
            .request(Method::PATCH, &label_path(label_id))
            .json(request);
        self.json(builder).await
    }

    /// `DELETE /v1/labels/{labelId}` (`deleteLabel`): admins; the label leaves every node.
    pub async fn delete_label(&self, label_id: Uuid) -> Result<()> {
        let builder = self.request(Method::DELETE, &label_path(label_id));
        self.empty(builder).await.map(drop)
    }

    /// `PUT /v1/files/{fileId}/labels/{labelId}` (`attachLabel`).
    pub async fn attach_label(&self, file_id: Uuid, label_id: Uuid) -> Result<()> {
        let builder = self.request(Method::PUT, &file_label_path(file_id, label_id));
        self.empty(builder).await.map(drop)
    }

    /// `DELETE /v1/files/{fileId}/labels/{labelId}` (`detachLabel`).
    pub async fn detach_label(&self, file_id: Uuid, label_id: Uuid) -> Result<()> {
        let builder = self.request(Method::DELETE, &file_label_path(file_id, label_id));
        self.empty(builder).await.map(drop)
    }
}
