//! Upload-only file requests: management (`/v1/folders/{folderId}/requests`,
//! `/v1/requests/{requestId}`) and the public upload side (`/v1/r/{token}`).
//!
//! The public operations never send the tenant header and send the bearer token only when the
//! client has one: a client built without [`Client::with_token`] uploads anonymously, one with a
//! token uploads as that user (required by requests with `requireSignIn`, 401 otherwise).
//! Answers to branch on: 404 `not_found` for an unknown token, 410 `link_gone` for an expired or
//! closed request, 413 and 415 past the request's limits, and 429 `rate_limited` with
//! [`Error::retry_after`](crate::Error::retry_after).

use reqwest::header::CONTENT_TYPE;
use reqwest::{Body, Method};
use rustdrive_api_types::PageQuery;
use rustdrive_api_types::file_requests::{
    CreateFileRequestRequest, CreatedFileRequest, FileRequest, FileRequestList, PublicFileRequest,
    RequestUploadQuery, UpdateFileRequestRequest, UploadReceipt,
};
use uuid::Uuid;

use crate::client::{Bearer, Client, token_segment};
use crate::error::Result;

fn folder_requests_path(folder_id: Uuid) -> Vec<String> {
    vec![
        "v1".to_owned(),
        "folders".to_owned(),
        folder_id.to_string(),
        "requests".to_owned(),
    ]
}

fn request_path(request_id: Uuid) -> Vec<String> {
    vec![
        "v1".to_owned(),
        "requests".to_owned(),
        request_id.to_string(),
    ]
}

impl Client {
    /// `GET /v1/folders/{folderId}/requests` (`listFileRequests`). Tokens are never returned
    /// here.
    pub async fn list_file_requests(
        &self,
        folder_id: Uuid,
        query: &PageQuery,
    ) -> Result<FileRequestList> {
        let builder = self
            .request(Method::GET, &folder_requests_path(folder_id))
            .query(query);
        self.json(builder).await
    }

    /// `POST /v1/folders/{folderId}/requests` (`createFileRequest`, needs `write` on the
    /// folder): the answer is the only time the request's token and URL are returned.
    pub async fn create_file_request(
        &self,
        folder_id: Uuid,
        request: &CreateFileRequestRequest,
    ) -> Result<CreatedFileRequest> {
        let builder = self
            .request(Method::POST, &folder_requests_path(folder_id))
            .json(request);
        self.json(builder).await
    }

    /// `PATCH /v1/requests/{requestId}` (`updateFileRequest`): change settings, or close it
    /// with `closed: true`.
    pub async fn update_file_request(
        &self,
        request_id: Uuid,
        request: &UpdateFileRequestRequest,
    ) -> Result<FileRequest> {
        let builder = self
            .request(Method::PATCH, &request_path(request_id))
            .json(request);
        self.json(builder).await
    }

    /// `DELETE /v1/requests/{requestId}` (`deleteFileRequest`); uploaded files stay.
    pub async fn delete_file_request(&self, request_id: Uuid) -> Result<()> {
        let builder = self.request(Method::DELETE, &request_path(request_id));
        self.empty(builder).await.map(drop)
    }

    /// `GET /v1/r/{token}` (`openFileRequest`): the request's title, instructions and limits.
    /// Sends the bearer token when the client has one; see
    /// [`Client::upload_to_file_request`] for opening and uploading anonymously.
    pub async fn open_file_request(&self, token: &str) -> Result<PublicFileRequest> {
        let builder = self.public_request(
            Method::GET,
            &["v1", "r", token_segment(token)?],
            Bearer::IfSet,
        );
        self.json_public(builder).await
    }

    /// `POST /v1/r/{token}/uploads` (`uploadToFileRequest`): one file's bytes in one streamed
    /// request; there is no resumable session. Anonymous uploaders must set
    /// `query.uploader_name`.
    ///
    /// A client with a token always uploads as that user, and the request's owner sees who
    /// uploaded. To upload anonymously (or when the token lacks `rustdrive:write` or has
    /// expired), call this on a client built without [`Client::with_token`].
    pub async fn upload_to_file_request(
        &self,
        token: &str,
        query: &RequestUploadQuery,
        body: impl Into<Body>,
    ) -> Result<UploadReceipt> {
        let builder = self
            .public_request(
                Method::POST,
                &["v1", "r", token_segment(token)?, "uploads"],
                Bearer::IfSet,
            )
            .query(query)
            .header(CONTENT_TYPE, "application/octet-stream")
            .body(body);
        self.json_public(builder).await
    }
}
