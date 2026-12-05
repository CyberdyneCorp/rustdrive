//! Threaded comments on files (owned by W2-COMMENTS; design D-3.5, decision C7). Readers list
//! threads; creating and replying need `comment`; the author edits or deletes, a manager
//! deletes any comment; any commenter resolves or reopens a thread. Mentions of users who
//! cannot read the file are 422 `invalid_mention`, before anything is written.

use rustdrive_api_types::comments::{
    Comment, CommentThreadList, CreateCommentRequest, ListCommentsQuery, UpdateCommentRequest,
};

use super::prelude::*;

/// List a file's threads, newest first, each with its replies.
#[utoipa::path(
    get,
    path = "/v1/files/{fileId}/comments",
    tag = "comments",
    operation_id = "listComments",
    params(("fileId" = Uuid, Path), ListCommentsQuery),
    responses(
        (status = 200, description = "One page of threads", body = CommentThreadList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn list_comments(
    _caller: RequireScope<Read>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiQuery(_query): ApiQuery<ListCommentsQuery>,
) -> ApiResult<Json<CommentThreadList>> {
    Err(ApiError::not_implemented("comments.list"))
}

/// Start a thread, or reply to one with `parentId`.
#[utoipa::path(
    post,
    path = "/v1/files/{fileId}/comments",
    tag = "comments",
    operation_id = "createComment",
    params(("fileId" = Uuid, Path)),
    request_body = CreateCommentRequest,
    responses(
        (status = 201, description = "The new comment", body = Comment),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn create_comment(
    _caller: RequireScope<Write>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiJson(_body): ApiJson<CreateCommentRequest>,
) -> ApiResult<(StatusCode, Json<Comment>)> {
    Err(ApiError::not_implemented("comments.create"))
}

/// Read one comment.
#[utoipa::path(
    get,
    path = "/v1/files/{fileId}/comments/{commentId}",
    tag = "comments",
    operation_id = "getComment",
    params(("fileId" = Uuid, Path), ("commentId" = Uuid, Path)),
    responses(
        (status = 200, description = "The comment", body = Comment),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn get_comment(
    _caller: RequireScope<Read>,
    ApiPath(_ids): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<Json<Comment>> {
    Err(ApiError::not_implemented("comments.get"))
}

/// Edit the body (author), or resolve or reopen a thread through its root (any commenter).
#[utoipa::path(
    patch,
    path = "/v1/files/{fileId}/comments/{commentId}",
    tag = "comments",
    operation_id = "updateComment",
    params(("fileId" = Uuid, Path), ("commentId" = Uuid, Path)),
    request_body = UpdateCommentRequest,
    responses(
        (status = 200, description = "The updated comment", body = Comment),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn update_comment(
    _caller: RequireScope<Write>,
    ApiPath(_ids): ApiPath<(Uuid, Uuid)>,
    ApiJson(_body): ApiJson<UpdateCommentRequest>,
) -> ApiResult<Json<Comment>> {
    Err(ApiError::not_implemented("comments.update"))
}

/// Delete a comment (author or manager). A root with replies stays as deleted for them.
#[utoipa::path(
    delete,
    path = "/v1/files/{fileId}/comments/{commentId}",
    tag = "comments",
    operation_id = "deleteComment",
    params(("fileId" = Uuid, Path), ("commentId" = Uuid, Path)),
    responses(
        (status = 204, description = "Deleted"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn delete_comment(
    _caller: RequireScope<Write>,
    ApiPath(_ids): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    Err(ApiError::not_implemented("comments.delete"))
}
