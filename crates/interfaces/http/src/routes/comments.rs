//! Threaded comments on files (owned by W2-COMMENTS; design D-3.5, decision C7). The rules
//! live in `rustdrive_application::usecases::comments`; this file maps HTTP to them. Readers
//! list threads; creating and replying need `comment`; the author edits or deletes, a manager
//! deletes any comment; any commenter resolves or reopens a thread. Mentions of users who
//! cannot read the file are 422 `invalid_mention`, before anything is written.

use axum::extract::State;
use rustdrive_api_types::annotations::{Anchor, Resolution};
use rustdrive_api_types::comments::{
    Comment, CommentThread, CommentThreadList, CreateCommentRequest, ListCommentsQuery,
    UpdateCommentRequest,
};
use rustdrive_application::AppError;
use rustdrive_application::ports::Thread;
use rustdrive_application::usecases::comments::{self as uc, CommentChange, NewComment};
use rustdrive_domain::{self as domain, CommentId, NodeId};

use super::files::page_request;
use super::prelude::*;
use crate::conventions::{PageTokens, QueryBinding};
use crate::state::AppState;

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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    tokens: PageTokens,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<ListCommentsQuery>,
) -> ApiResult<Json<CommentThreadList>> {
    let resolved = query.resolved.map(|r| r.to_string()).unwrap_or_default();
    let binding = QueryBinding::new("comments.list")
        .param("fileId", &id.to_string())
        .param("resolved", &resolved);
    let now = app.services.clock.now();
    let after = tokens.verify_opt(ctx.tenant, &binding, query.page_token.as_deref(), now)?;
    let page = page_request(after, query.page_size);
    let node = NodeId::from_uuid(id);
    let threads = uc::list_comments(&app.services, &ctx, node, query.resolved, &page).await?;
    Ok(Json(CommentThreadList {
        next_page_token: threads
            .next
            .map(|c| tokens.sign(ctx.tenant, &binding, &c, now))
            .transpose()?,
        threads: threads
            .items
            .iter()
            .map(thread_dto)
            .collect::<Result<_, _>>()?,
    }))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(body): ApiJson<CreateCommentRequest>,
) -> ApiResult<(StatusCode, Json<Comment>)> {
    let cmd = NewComment {
        node: NodeId::from_uuid(id),
        body: body.body,
        anchor: body.anchor,
        parent: body.parent_id.map(CommentId::from_uuid),
    };
    let comment = uc::create_comment(&app.services, &ctx, cmd).await?;
    Ok((StatusCode::CREATED, Json(comment_dto(&comment)?)))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    ApiPath((file, id)): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<Json<Comment>> {
    let (node, id) = (NodeId::from_uuid(file), CommentId::from_uuid(id));
    let comment = uc::get_comment(&app.services, &ctx, node, id).await?;
    Ok(Json(comment_dto(&comment)?))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath((file, id)): ApiPath<(Uuid, Uuid)>,
    ApiJson(body): ApiJson<UpdateCommentRequest>,
) -> ApiResult<Json<Comment>> {
    let (node, id) = (NodeId::from_uuid(file), CommentId::from_uuid(id));
    let change = CommentChange {
        body: body.body,
        resolved: body.resolved,
    };
    let comment = uc::update_comment(&app.services, &ctx, node, id, change).await?;
    Ok(Json(comment_dto(&comment)?))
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
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath((file, id)): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    let (node, id) = (NodeId::from_uuid(file), CommentId::from_uuid(id));
    uc::delete_comment(&app.services, &ctx, node, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn thread_dto(thread: &Thread) -> Result<CommentThread, AppError> {
    Ok(CommentThread {
        root: comment_dto(&thread.root)?,
        replies: thread
            .replies
            .iter()
            .map(comment_dto)
            .collect::<Result<_, _>>()?,
    })
}

fn comment_dto(comment: &domain::Comment) -> Result<Comment, AppError> {
    // The domain writes the same JSON form the API's tagged enum reads.
    let anchor = comment
        .anchor
        .map(|a| serde_json::from_value::<Anchor>(a.to_json()))
        .transpose()
        .map_err(|e| AppError::internal(format!("anchor of comment {}: {e}", comment.id)))?;
    Ok(Comment {
        id: comment.id.as_uuid(),
        file_id: comment.node.as_uuid(),
        thread_id: comment.thread.as_uuid(),
        parent_id: comment.parent.map(|p| p.as_uuid()),
        author: comment.author.as_str().to_owned(),
        body: comment.body.as_ref().map(|b| b.as_str().to_owned()),
        anchor,
        mentions: comment
            .mentions
            .iter()
            .map(|m| m.as_str().to_owned())
            .collect(),
        created_at: comment.created_at,
        edited_at: comment.edited_at,
        deleted_at: comment.deleted_at,
        resolution: comment.resolution.as_ref().map(|r| Resolution {
            resolved_by: r.by.as_str().to_owned(),
            resolved_at: r.at,
        }),
    })
}
