//! Get, list, update, copy and permanently delete files and folders (owned by W3-TREE). The
//! rules live in `rustdrive_application::usecases::tree`; this file maps HTTP to them.

use axum::extract::State;
use axum::response::IntoResponse;
use rustdrive_api_types::files::{
    CopyFileRequest, File, FileKind, FileList, GetFileQuery, ListFilesQuery, OrderBy,
    UpdateFileRequest,
};
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_application::ports::tree_repo::{ChildOrder, ChildOrderKey, ChildQuery};
use rustdrive_application::usecases::tree::{self as uc, NodeView};
use rustdrive_application::{AppError, ErrorCode};
use rustdrive_domain::{Node, NodeId, NodeKind};

use super::prelude::*;
use crate::conventions::{EntityTag, Fields, IfMatch, PageTokens, QueryBinding, Tagged};
use crate::state::AppState;

/// List a folder's children, or search.
///
/// Exactly one of `parentId` and `q`. With `parentId`: folders first by default, then by
/// `orderBy`; trashed children only with `trashed=true`.
/// Only children the caller can read are listed. In a folder the caller cannot read (they hold
/// grants on some children only) a page can be short, even empty, while `nextPageToken` is
/// present: only a missing `nextPageToken` ends the listing. A folder the caller cannot read and
/// holds nothing readable in answers 404.
#[utoipa::path(
    get,
    path = "/v1/files",
    tag = "files",
    operation_id = "listFiles",
    params(ListFilesQuery),
    responses(
        (status = 200, description = "One page of children or search results", body = FileList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn list_files(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    tokens: PageTokens,
    ApiQuery(query): ApiQuery<ListFilesQuery>,
) -> ApiResult<impl IntoResponse> {
    let fields = Fields::parse(query.fields.as_deref())?;
    let parent = listed_folder(&query)?;
    let child_query = child_query(&query)?;
    let binding = list_binding(parent, child_query);
    let now = app.services.clock.now();
    let after = tokens.verify_opt(ctx.tenant, &binding, query.page_token.as_deref(), now)?;
    let cmd = uc::ListChildren {
        parent,
        query: child_query,
        page: page_request(after, query.page_size),
    };
    let page = uc::list_children(&app.services, &ctx, cmd).await?;
    let list = file_list(page, |cursor| {
        tokens.sign(ctx.tenant, &binding, cursor, now)
    })?;
    fields.respond_items(&list, "files")
}

/// The folder a listing reads (decision C9): exactly one of `parentId` and `q`, and search is
/// not implemented yet (W3-SEARCH, 501 until then).
fn listed_folder(query: &ListFilesQuery) -> ApiResult<NodeId> {
    match (query.parent_id, query.q.as_deref()) {
        (Some(parent), None) => Ok(NodeId::from_uuid(parent)),
        (None, Some(_)) => Err(search_query_error(query)),
        _ => Err(ApiError::new(
            ErrorCode::InvalidRequest,
            "send exactly one of `parentId` (list a folder) and `q` (search)",
        )),
    }
}

/// A search request's error until search lands: 400 for the folder-listing parameters it does
/// not take, 501 otherwise.
fn search_query_error(query: &ListFilesQuery) -> ApiError {
    if query.trashed.is_some() || query.folders_first.is_some() {
        return ApiError::new(
            ErrorCode::InvalidRequest,
            "`trashed` and `foldersFirst` do not apply to a search; use the `trashed` term",
        );
    }
    ApiError::not_implemented("search (`q`)")
}

fn child_query(query: &ListFilesQuery) -> ApiResult<ChildQuery> {
    let key = match query.order_by.unwrap_or_default() {
        OrderBy::Name => ChildOrderKey::Name,
        OrderBy::ModifiedTime => ChildOrderKey::Modified,
        OrderBy::Size => ChildOrderKey::Size,
        OrderBy::CreatedTime => {
            return Err(ApiError::new(
                ErrorCode::InvalidRequest,
                "`createdTime` orders search results only",
            ));
        }
    };
    Ok(ChildQuery {
        order: ChildOrder {
            key,
            descending: query.descending.unwrap_or(false),
            folders_first: query.folders_first.unwrap_or(true),
        },
        trashed: query.trashed.unwrap_or(false),
    })
}

/// A page token only continues the listing (folder, order and filter) that issued it.
fn list_binding(parent: NodeId, child: ChildQuery) -> QueryBinding {
    QueryBinding::new("files.list")
        .param("parentId", &parent.to_string())
        .param("orderBy", &format!("{:?}", child.order.key))
        .param("descending", &child.order.descending.to_string())
        .param("foldersFirst", &child.order.folders_first.to_string())
        .param("trashed", &child.trashed.to_string())
}

/// The page after `after` (the first without one) with `size` items, 100 by default.
pub(crate) fn page_request(after: Option<PageCursor>, size: Option<u16>) -> PageRequest {
    let limit = size.unwrap_or(rustdrive_api_types::DEFAULT_PAGE_SIZE);
    match after {
        Some(cursor) => PageRequest::after(cursor, limit),
        None => PageRequest::first(limit),
    }
}

/// A page of views as a [`FileList`], its cursor signed by `sign`.
pub(crate) fn file_list(
    page: Page<NodeView>,
    sign: impl Fn(&PageCursor) -> Result<String, AppError>,
) -> ApiResult<FileList> {
    let next_page_token = page.next.as_ref().map(sign).transpose()?;
    Ok(FileList {
        files: page.items.iter().map(file_dto).collect(),
        next_page_token,
    })
}

/// Get a file's or folder's metadata.
#[utoipa::path(
    get,
    path = "/v1/files/{fileId}",
    tag = "files",
    operation_id = "getFile",
    params(("fileId" = Uuid, Path), GetFileQuery),
    responses(
        (status = 200, description = "The file", body = File),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn get_file(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Read>,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<GetFileQuery>,
) -> ApiResult<impl IntoResponse> {
    let fields = Fields::parse(query.fields.as_deref())?;
    let view = uc::get_node(&app.services, &ctx, NodeId::from_uuid(id)).await?;
    Ok(Tagged(etag(&view.node), fields.respond(&file_dto(&view))?))
}

/// Rename, move, star, describe, or mark a folder confidential.
///
/// Honors `If-Match`. Starring needs read access, renaming and describing write access, and
/// marking confidential manage access. A move needs write access on the file, on its current
/// folder and on the destination folder, and checks for cycles and the nesting limit; a file
/// moved by someone else while the move was being checked answers 409 `conflict`.
#[utoipa::path(
    patch,
    path = "/v1/files/{fileId}",
    tag = "files",
    operation_id = "updateFile",
    params(("fileId" = Uuid, Path)),
    request_body = UpdateFileRequest,
    responses(
        (status = 200, description = "The updated file", body = File),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn update_file(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    if_match: IfMatch,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(request): ApiJson<UpdateFileRequest>,
) -> ApiResult<Tagged<Json<File>>> {
    let cmd = uc::UpdateNode {
        name: request.name,
        parent: request.parent_id.map(NodeId::from_uuid),
        description: request.description,
        confidential: request.confidential,
        starred: request.starred,
        ..uc::UpdateNode::new(NodeId::from_uuid(id))
    };
    let precondition = |node: &Node| if_match.check(&etag(node)).map_err(|e| e.0);
    let view = uc::update_node(&app.services, &ctx, cmd, precondition).await?;
    Ok(tagged(&view))
}

/// Permanently delete a file or folder and its subtree (manage access only).
#[utoipa::path(
    delete,
    path = "/v1/files/{fileId}",
    tag = "files",
    operation_id = "deleteFile",
    params(("fileId" = Uuid, Path)),
    responses(
        (status = 204, description = "Deleted"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn delete_file(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    uc::delete_node(&app.services, &ctx, NodeId::from_uuid(id)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Copy a file or folder subtree. Content is shared by reference: no bytes are copied.
///
/// Without `name` the copy keeps the source's name, suffixed ` (n)` when it is taken; an
/// explicit name that is taken answers 409 `name_conflict`.
#[utoipa::path(
    post,
    path = "/v1/files/{fileId}/copy",
    tag = "files",
    operation_id = "copyFile",
    params(("fileId" = Uuid, Path)),
    request_body = CopyFileRequest,
    responses(
        (status = 201, description = "The copy", body = File),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn copy_file(
    State(app): State<AppState>,
    RequireScope { ctx, .. }: RequireScope<Write>,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(request): ApiJson<CopyFileRequest>,
) -> ApiResult<(StatusCode, Tagged<Json<File>>)> {
    let cmd = uc::CopyNode {
        source: NodeId::from_uuid(id),
        parent: request.parent_id.map(NodeId::from_uuid),
        name: request.name,
    };
    let view = uc::copy_node(&app.services, &ctx, cmd).await?;
    Ok((StatusCode::CREATED, tagged(&view)))
}

/// A node's entity tag: it changes with every change of the node's own state.
pub(crate) fn etag(node: &Node) -> EntityTag {
    EntityTag::for_revision(node.id.as_uuid(), node.revision)
}

/// The view as a [`File`] carrying its `ETag`.
pub(crate) fn tagged(view: &NodeView) -> Tagged<Json<File>> {
    Tagged(etag(&view.node), Json(file_dto(view)))
}

/// The caller's view of a node on the wire.
pub(crate) fn file_dto(view: &NodeView) -> File {
    let node = &view.node;
    let (kind, shortcut_target_id) = match node.kind {
        NodeKind::Folder => (FileKind::Folder, None),
        NodeKind::File => (FileKind::File, None),
        NodeKind::Shortcut { target } => (FileKind::Shortcut, Some(target.as_uuid())),
    };
    File {
        id: node.id.as_uuid(),
        name: node.name.to_string(),
        kind,
        drive_id: node.drive.as_uuid(),
        parent_id: node.parent.map(|p| p.as_uuid()),
        mime_type: node.mime_type.clone(),
        size: node.size,
        etag: etag(node).to_string(),
        current_version_id: node.current_version.map(|v| v.as_uuid()),
        shortcut_target_id,
        description: node.description.clone(),
        starred: view.starred,
        trashed: node.is_trashed(),
        trashed_at: node.trash.as_ref().map(|t| t.at),
        confidential: node.confidential,
        created_by: node.created_by.as_str().to_owned(),
        created_at: node.created_at,
        modified_at: node.updated_at,
        labels: None,
        metadata: None,
    }
}
