//! Threaded comments on files (`/v1/files/{fileId}/comments`).

use reqwest::Method;
use rustdrive_api_types::comments::{
    Comment, CommentThreadList, CreateCommentRequest, ListCommentsQuery, UpdateCommentRequest,
};
use uuid::Uuid;

use crate::client::Client;
use crate::error::Result;
use crate::files::file_path;

fn comment_path(file_id: Uuid, comment_id: Uuid) -> Vec<String> {
    file_path(file_id, &["comments", &comment_id.to_string()])
}

impl Client {
    /// `GET /v1/files/{fileId}/comments` (`listComments`): threads, newest first.
    pub async fn list_comments(
        &self,
        file_id: Uuid,
        query: &ListCommentsQuery,
    ) -> Result<CommentThreadList> {
        let builder = self
            .request(Method::GET, &file_path(file_id, &["comments"]))
            .query(query);
        self.json(builder).await
    }

    /// `POST /v1/files/{fileId}/comments` (`createComment`): a thread, or a reply with
    /// `parentId`. Mentioning a user who cannot read the file is 422 `invalid_mention`.
    pub async fn create_comment(
        &self,
        file_id: Uuid,
        request: &CreateCommentRequest,
    ) -> Result<Comment> {
        let builder = self
            .request(Method::POST, &file_path(file_id, &["comments"]))
            .json(request);
        self.json(builder).await
    }

    /// `GET /v1/files/{fileId}/comments/{commentId}` (`getComment`).
    pub async fn get_comment(&self, file_id: Uuid, comment_id: Uuid) -> Result<Comment> {
        let builder = self.request(Method::GET, &comment_path(file_id, comment_id));
        self.json(builder).await
    }

    /// `PATCH /v1/files/{fileId}/comments/{commentId}` (`updateComment`): edit the body
    /// (author), or resolve or reopen a thread through its root.
    pub async fn update_comment(
        &self,
        file_id: Uuid,
        comment_id: Uuid,
        request: &UpdateCommentRequest,
    ) -> Result<Comment> {
        let builder = self
            .request(Method::PATCH, &comment_path(file_id, comment_id))
            .json(request);
        self.json(builder).await
    }

    /// `DELETE /v1/files/{fileId}/comments/{commentId}` (`deleteComment`).
    pub async fn delete_comment(&self, file_id: Uuid, comment_id: Uuid) -> Result<()> {
        let builder = self.request(Method::DELETE, &comment_path(file_id, comment_id));
        self.empty(builder).await.map(drop)
    }
}
