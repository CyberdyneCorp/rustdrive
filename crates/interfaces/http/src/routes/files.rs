//! Get, list, search, update, copy and permanently delete files and folders (owned by W3-TREE;
//! search and the `fields` expansions by W3-SEARCH). The rules live in
//! `rustdrive_application::usecases::{tree, search}`; this file maps HTTP to them.

use std::collections::BTreeMap;

use axum::response::IntoResponse;
use rustdrive_api_types::files::{
    CopyFileRequest, File, FileKind, FileList, GetFileQuery, ListFilesQuery, OrderBy,
    UpdateFileRequest,
};
use rustdrive_application::Services;
use rustdrive_application::ports::page::{Page, PageCursor, PageRequest};
use rustdrive_application::ports::tree_repo::{ChildOrder, ChildOrderKey, ChildQuery};
use rustdrive_application::ports::{SearchOrder, SearchOrderKey};
use rustdrive_application::usecases::ai::describable;
use rustdrive_application::usecases::metadata::list_metadata;
use rustdrive_application::usecases::search::{self, SearchFiles};
use rustdrive_application::usecases::tree::{self as uc, NodeView};
use rustdrive_application::{AppError, ErrorCode, RequestContext};
use rustdrive_domain::{Label, MetadataEntry, Node, NodeId, NodeKind};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::labels::label_dto;
use super::prelude::*;
use crate::conventions::{EntityTag, Fields, IfMatch, PageTokens, QueryBinding, Tagged};

/// List a folder's children, or search.
///
/// Exactly one of `parentId` and `q`.
///
/// With `parentId`: folders first by default, then by `orderBy`; trashed children only with
/// `trashed=true`. Only children the caller can read are listed. In a folder the caller cannot
/// read (they hold grants on some children only) a page can be short, even empty, while
/// `nextPageToken` is present: only a missing `nextPageToken` ends the listing. A folder the
/// caller cannot read and holds nothing readable in answers 404.
///
/// With `q`: the nodes matching the filter expression in every drive the caller reads and
/// every subtree shared with them, their groups or their organization, newest change first
/// unless `orderBy` says otherwise (`descending` defaults to `true` without `orderBy`, `false`
/// with it). `pageSize` is 1 to 100, default 50. A page may be short, even empty, while
/// `nextPageToken` is present (one request examines a bounded number of candidates); only a
/// missing `nextPageToken` ends the search. No total is returned. A query that does not parse
/// answers 400 `invalid_query` with the character `offset` of the error.
///
/// `fields=labels` adds each item's labels (one read per page).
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
    RequireScope { ctx, services, .. }: RequireScope<Read>,
    tokens: PageTokens,
    ApiQuery(query): ApiQuery<ListFilesQuery>,
) -> ApiResult<impl IntoResponse> {
    let fields = Fields::parse(query.fields.as_deref())?;
    let call = Listing {
        services: &services,
        ctx: &ctx,
        tokens: &tokens,
        query: &query,
    };
    let mut list = match (query.parent_id, query.q.as_deref()) {
        (Some(parent), None) => call.folder(NodeId::from_uuid(parent)).await?,
        (None, Some(q)) => call.search(q).await?,
        _ => {
            return Err(ApiError::new(
                ErrorCode::InvalidRequest,
                "send exactly one of `parentId` (list a folder) and `q` (search)",
            ));
        }
    };
    if fields.names("labels") {
        with_labels(&services, &ctx, &mut list.files).await?;
    }
    fields.respond_items(&list, "files")
}

/// One `GET /v1/files` request.
struct Listing<'a> {
    services: &'a Services,
    ctx: &'a RequestContext,
    tokens: &'a PageTokens,
    query: &'a ListFilesQuery,
}

impl Listing<'_> {
    /// A page of `parent`'s children.
    async fn folder(&self, parent: NodeId) -> ApiResult<FileList> {
        let child_query = child_query(self.query)?;
        let binding = list_binding(parent, child_query);
        let tenant = self.ctx.tenant;
        let now = self.services.clock.now();
        let token = self.query.page_token.as_deref();
        let after = self.tokens.verify_opt(tenant, &binding, token, now)?;
        let cmd = uc::ListChildren {
            parent,
            query: child_query,
            page: page_request(after, self.query.page_size),
        };
        let page = uc::list_children(self.services, self.ctx, cmd).await?;
        file_list(self.services, self.ctx, page, |cursor| {
            self.tokens.sign(tenant, &binding, cursor, now)
        })
        .await
    }

    /// A page of the search `q` (decision C9).
    async fn search(&self, q: &str) -> ApiResult<FileList> {
        if self.query.trashed.is_some() || self.query.folders_first.is_some() {
            return Err(ApiError::new(
                ErrorCode::InvalidRequest,
                "`trashed` and `foldersFirst` do not apply to a search; use the `trashed` term",
            ));
        }
        let order = search_order(self.query);
        let binding = search_binding(q, order);
        let tenant = self.ctx.tenant;
        let now = self.services.clock.now();
        let token = self.query.page_token.as_deref();
        let cmd = SearchFiles {
            query: q.to_owned(),
            order,
            after: self.tokens.verify_opt(tenant, &binding, token, now)?,
            page_size: self.query.page_size.unwrap_or(search::DEFAULT_PAGE_SIZE),
        };
        let page = search::search_files(self.services, self.ctx, cmd).await?;
        file_list(self.services, self.ctx, page, |cursor| {
            self.tokens.sign(tenant, &binding, cursor, now)
        })
        .await
    }
}

/// The order of a search: `modifiedTime` descending without `orderBy`; with it, ascending
/// unless `descending=true`.
fn search_order(query: &ListFilesQuery) -> SearchOrder {
    let key = match query.order_by {
        None | Some(OrderBy::ModifiedTime) => SearchOrderKey::Modified,
        Some(OrderBy::Name) => SearchOrderKey::Name,
        Some(OrderBy::Size) => SearchOrderKey::Size,
        Some(OrderBy::CreatedTime) => SearchOrderKey::Created,
    };
    SearchOrder {
        key,
        descending: query.descending.unwrap_or(query.order_by.is_none()),
    }
}

/// A search's page token only continues the same query in the same order. The order is bound
/// by its `orderBy` wire name, so renaming a Rust variant does not invalidate issued tokens.
fn search_binding(q: &str, order: SearchOrder) -> QueryBinding {
    QueryBinding::new("files.search")
        .param("q", q)
        .param("orderBy", order_by_name(order.key))
        .param("descending", &order.descending.to_string())
}

/// The `orderBy` value that selects `key`.
const fn order_by_name(key: SearchOrderKey) -> &'static str {
    match key {
        SearchOrderKey::Name => "name",
        SearchOrderKey::Modified => "modifiedTime",
        SearchOrderKey::Created => "createdTime",
        SearchOrderKey::Size => "size",
    }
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
pub(crate) async fn file_list(
    services: &Services,
    ctx: &RequestContext,
    page: Page<NodeView>,
    sign: impl Fn(&PageCursor) -> Result<String, AppError>,
) -> ApiResult<FileList> {
    let next_page_token = page.next.as_ref().map(sign).transpose()?;
    let describable = describable(services, ctx, page.items.iter().map(|v| &v.node)).await;
    let file = |v: &NodeView| file_dto(services, v, describable.contains(&v.node.id));
    Ok(FileList {
        files: page.items.iter().map(file).collect(),
        next_page_token,
    })
}

/// Sets the `labels` expansion of every file of a page, with one read (decision C10).
async fn with_labels(
    services: &Services,
    ctx: &RequestContext,
    files: &mut [File],
) -> ApiResult<()> {
    let ids: Vec<NodeId> = files.iter().map(|f| NodeId::from_uuid(f.id)).collect();
    let mut labels = search::labels_of(services, ctx, &ids).await?;
    for file in files {
        let of_file = labels
            .remove(&NodeId::from_uuid(file.id))
            .unwrap_or_default();
        file.labels = Some(of_file.into_iter().map(label_dto).collect());
    }
    Ok(())
}

/// Get a file's or folder's metadata.
///
/// `fields` may name two expansions, returned only when named: `labels` (the node's labels)
/// and `metadata` (every stored metadata document, by namespace). A response with an
/// expansion carries an `ETag` that also changes with the expanded labels and documents (a
/// metadata write does not change the node's own `etag`); send the `etag` property, not that
/// header, in `If-Match` when updating the file.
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
    RequireScope { ctx, services, .. }: RequireScope<Read>,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<GetFileQuery>,
) -> ApiResult<impl IntoResponse> {
    let fields = Fields::parse(query.fields.as_deref())?;
    let id = NodeId::from_uuid(id);
    let view = uc::get_node(&services, &ctx, id).await?;
    let mut file = one_file(&services, &ctx, &view).await;
    let mut tag = ExpandedTag::new(&view.node);
    if fields.names("metadata") {
        let docs = list_metadata(&services, &ctx, id).await?;
        tag.metadata(&docs);
        file.metadata = Some(metadata_map(docs));
    }
    if fields.names("labels") {
        let labels = search::labels_of(&services, &ctx, &[id]).await?;
        let labels = labels.into_values().next().unwrap_or_default();
        tag.labels(&labels);
        file.labels = Some(labels.into_iter().map(label_dto).collect());
    }
    Ok(Tagged(tag.finish(), fields.respond(&file)?))
}

/// The documents of `fields=metadata`, by namespace.
fn metadata_map(docs: Vec<MetadataEntry>) -> BTreeMap<String, Value> {
    docs.into_iter()
        .map(|e| {
            (
                e.namespace.to_string(),
                Value::Object(e.doc.as_map().clone()),
            )
        })
        .collect()
}

/// The `ETag` of a get response: the node's own tag, folded with every expansion it embeds,
/// so it changes when an embedded document or label changes even though the node did not.
struct ExpandedTag {
    node: EntityTag,
    hash: Option<Sha256>,
}

impl ExpandedTag {
    fn new(node: &Node) -> Self {
        Self {
            node: etag(node),
            hash: None,
        }
    }

    fn hash(&mut self) -> &mut Sha256 {
        let node = &self.node;
        self.hash.get_or_insert_with(|| {
            let mut hash = Sha256::new();
            hash.update(node.to_string().as_bytes());
            hash
        })
    }

    /// Folds in each document's own tag (its node, namespace and revision).
    fn metadata(&mut self, docs: &[MetadataEntry]) {
        let hash = self.hash();
        hash.update(b"metadata");
        for doc in docs {
            hash.update(super::metadata::etag(doc).to_string().as_bytes());
        }
    }

    /// Folds in each label's ID, name and color.
    fn labels(&mut self, labels: &[Label]) {
        let hash = self.hash();
        hash.update(b"labels");
        for label in labels {
            hash.update(label.id.as_uuid().as_bytes());
            hash.update(label.name.as_str().as_bytes());
            hash.update([0]);
            hash.update(label.color.as_str().as_bytes());
        }
    }

    fn finish(self) -> EntityTag {
        match self.hash {
            None => self.node,
            Some(hash) => {
                let digest = hex::encode(hash.finalize());
                EntityTag::strong(format!("x{}", &digest[..32]))
                    .expect("hex digits are valid tag characters")
            }
        }
    }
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
    RequireScope { ctx, services, .. }: RequireScope<Write>,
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
    let view = uc::update_node(&services, &ctx, cmd, precondition).await?;
    Ok(tagged(&services, &ctx, &view).await)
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
    RequireScope { ctx, services, .. }: RequireScope<Write>,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    uc::delete_node(&services, &ctx, NodeId::from_uuid(id)).await?;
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
    RequireScope { ctx, services, .. }: RequireScope<Write>,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(request): ApiJson<CopyFileRequest>,
) -> ApiResult<(StatusCode, Tagged<Json<File>>)> {
    let cmd = uc::CopyNode {
        source: NodeId::from_uuid(id),
        parent: request.parent_id.map(NodeId::from_uuid),
        name: request.name,
    };
    let view = uc::copy_node(&services, &ctx, cmd).await?;
    Ok((StatusCode::CREATED, tagged(&services, &ctx, &view).await))
}

/// A node's entity tag: it changes with every change of the node's own state.
pub(crate) fn etag(node: &Node) -> EntityTag {
    EntityTag::for_revision(node.id.as_uuid(), node.revision)
}

/// The view as a [`File`] carrying its `ETag`.
pub(crate) async fn tagged(
    services: &Services,
    ctx: &RequestContext,
    view: &NodeView,
) -> Tagged<Json<File>> {
    let file = one_file(services, ctx, view).await;
    Tagged(etag(&view.node), Json(file))
}

/// A single node as the caller sees it.
async fn one_file(services: &Services, ctx: &RequestContext, view: &NodeView) -> File {
    let describable = describable(services, ctx, [&view.node]).await;
    file_dto(services, view, !describable.is_empty())
}

/// The caller's view of a node on the wire. `hasThumbnail` follows `thumbnails.*` (TH6).
pub(crate) fn file_dto(services: &Services, view: &NodeView, can_describe: bool) -> File {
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
        has_thumbnail: services.settings.thumbnails.offers(node),
        can_describe,
        created_by: node.created_by.as_str().to_owned(),
        created_at: node.created_at,
        modified_at: node.updated_at,
        labels: None,
        metadata: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The binding is part of every issued search token: it must not follow Rust names.
    #[test]
    fn a_search_binding_names_the_order_by_its_wire_value() {
        let order = SearchOrder {
            key: SearchOrderKey::Modified,
            descending: true,
        };
        let expected = QueryBinding::new("files.search")
            .param("q", "label:finance")
            .param("orderBy", "modifiedTime")
            .param("descending", "true");
        assert_eq!(search_binding("label:finance", order), expected);
        let names = [
            (SearchOrderKey::Name, "name"),
            (SearchOrderKey::Created, "createdTime"),
            (SearchOrderKey::Size, "size"),
        ];
        for (key, name) in names {
            assert_eq!(order_by_name(key), name);
        }
    }
}
