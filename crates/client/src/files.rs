//! Files, folders, shortcuts and the trash (`/v1/files`, `/v1/trash`).

use reqwest::header::IF_NONE_MATCH;
use reqwest::{Method, StatusCode};
use rustdrive_api_types::files::{
    CopyFileRequest, CreateFileRequest, EmptiedTrash, File, FileList, GetFileQuery, ListFilesQuery,
    TrashQuery, UpdateFileRequest,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::client::{Client, decode, idempotency_key, if_match};
use crate::error::Result;
use crate::pagination::Page;

/// A file with only the properties requested through `fields=`.
pub type PartialFile = Map<String, Value>;

/// A page of [`PartialFile`]s, from [`Client::list_files_fields`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PartialFileList {
    pub files: Vec<PartialFile>,
    #[serde(default)]
    pub next_page_token: Option<String>,
}

impl Page for PartialFileList {
    type Item = PartialFile;
    fn into_parts(self) -> (Vec<PartialFile>, Option<String>) {
        (self.files, self.next_page_token)
    }
}

const FILES: &str = "files";
const V1: &str = "v1";

impl Client {
    /// `GET /v1/files` (`listFiles`): one page of a folder's children. Leave `fields` unset;
    /// partial listings go through [`Client::list_files_fields`].
    pub async fn list_files(&self, query: &ListFilesQuery) -> Result<FileList> {
        self.json(self.request(Method::GET, &[V1, FILES]).query(query))
            .await
    }

    /// `GET /v1/files?fields=...` (`listFiles`): children with only the requested properties.
    pub async fn list_files_fields(&self, query: &ListFilesQuery) -> Result<PartialFileList> {
        self.json(self.request(Method::GET, &[V1, FILES]).query(query))
            .await
    }

    /// `POST /v1/files` with a JSON body (`createFile`): create a folder or shortcut. With an
    /// idempotency key, a retry within 24 hours returns the original answer.
    pub async fn create_file(
        &self,
        request: &CreateFileRequest,
        idempotency: Option<&str>,
    ) -> Result<File> {
        let builder = self.request(Method::POST, &[V1, FILES]).json(request);
        self.json(idempotency_key(builder, idempotency)).await
    }

    /// `GET /v1/files/{fileId}` (`getFile`).
    pub async fn get_file(&self, file_id: Uuid) -> Result<File> {
        self.json(self.request(Method::GET, &file_path(file_id, &[])))
            .await
    }

    /// `GET /v1/files/{fileId}` with `If-None-Match`: `None` when the file still has `etag`.
    pub async fn get_file_if_none_match(&self, file_id: Uuid, etag: &str) -> Result<Option<File>> {
        let builder = self
            .request(Method::GET, &file_path(file_id, &[]))
            .header(IF_NONE_MATCH, etag);
        let response = self.send(builder).await?;
        if response.status() == StatusCode::NOT_MODIFIED {
            return Ok(None);
        }
        decode(response).await.map(Some)
    }

    /// `GET /v1/files/{fileId}?fields=...` (`getFile`): only the requested properties, e.g.
    /// `"id,name"`.
    pub async fn get_file_fields(&self, file_id: Uuid, fields: &str) -> Result<PartialFile> {
        let query = GetFileQuery {
            fields: Some(fields.to_owned()),
        };
        let builder = self
            .request(Method::GET, &file_path(file_id, &[]))
            .query(&query);
        self.json(builder).await
    }

    /// `PATCH /v1/files/{fileId}` (`updateFile`): rename, move, star, describe or mark
    /// confidential. With `etag`, fails with 412 `precondition_failed` if the file changed.
    pub async fn update_file(
        &self,
        file_id: Uuid,
        request: &UpdateFileRequest,
        etag: Option<&str>,
    ) -> Result<File> {
        let builder = self
            .request(Method::PATCH, &file_path(file_id, &[]))
            .json(request);
        self.json(if_match(builder, etag)).await
    }

    /// `DELETE /v1/files/{fileId}` (`deleteFile`): permanently delete a file or folder.
    pub async fn delete_file(&self, file_id: Uuid) -> Result<()> {
        self.empty(self.request(Method::DELETE, &file_path(file_id, &[])))
            .await
            .map(drop)
    }

    /// `POST /v1/files/{fileId}/copy` (`copyFile`).
    pub async fn copy_file(
        &self,
        file_id: Uuid,
        request: &CopyFileRequest,
        idempotency: Option<&str>,
    ) -> Result<File> {
        let builder = self
            .request(Method::POST, &file_path(file_id, &["copy"]))
            .json(request);
        self.json(idempotency_key(builder, idempotency)).await
    }

    /// `POST /v1/files/{fileId}/trash` (`trashFile`).
    pub async fn trash_file(&self, file_id: Uuid) -> Result<File> {
        self.json(self.request(Method::POST, &file_path(file_id, &["trash"])))
            .await
    }

    /// `POST /v1/files/{fileId}/restore` (`restoreFile`): take a file out of the trash.
    pub async fn restore_file(&self, file_id: Uuid) -> Result<File> {
        self.json(self.request(Method::POST, &file_path(file_id, &["restore"])))
            .await
    }

    /// `GET /v1/trash` (`listTrash`): one page of a drive's trash.
    pub async fn list_trash(&self, query: &TrashQuery) -> Result<FileList> {
        self.json(self.request(Method::GET, &[V1, "trash"]).query(query))
            .await
    }

    /// `DELETE /v1/trash` (`emptyTrash`): permanently delete everything in a drive's trash
    /// but what the organization's retention rules keep.
    pub async fn empty_trash(&self, drive_id: Uuid) -> Result<EmptiedTrash> {
        let query = TrashQuery {
            drive_id,
            page_size: None,
            page_token: None,
        };
        let builder = self.request(Method::DELETE, &[V1, "trash"]).query(&query);
        self.json(builder).await
    }
}

/// `/v1/files/{fileId}/...` as path segments.
pub(crate) fn file_path(file_id: Uuid, rest: &[&str]) -> Vec<String> {
    let mut segments = vec![V1.to_owned(), FILES.to_owned(), file_id.to_string()];
    segments.extend(rest.iter().map(|s| (*s).to_owned()));
    segments
}
