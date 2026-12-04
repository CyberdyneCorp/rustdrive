//! Share-link management (owned by W3-LINKS). Every operation needs `manage` on the linked
//! node; responses never contain a link's token, except the one creating it.

use rustdrive_api_types::PageQuery;
use rustdrive_api_types::links::{CreateLinkRequest, CreatedShareLink, ShareLinkList};

use super::prelude::*;

/// List a node's share links, newest first.
#[utoipa::path(
    get,
    path = "/v1/files/{fileId}/links",
    tag = "links",
    operation_id = "listLinks",
    params(("fileId" = Uuid, Path), PageQuery),
    responses(
        (status = 200, description = "One page of links", body = ShareLinkList),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:read"])),
)]
pub(crate) async fn list_links(
    _caller: RequireScope<Read>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiQuery(_query): ApiQuery<PageQuery>,
) -> ApiResult<Json<ShareLinkList>> {
    Err(ApiError::not_implemented("links.list"))
}

/// Create a share link. The answer carries the URL and token; nothing returns them again.
#[utoipa::path(
    post,
    path = "/v1/files/{fileId}/links",
    tag = "links",
    operation_id = "createLink",
    params(("fileId" = Uuid, Path)),
    request_body = CreateLinkRequest,
    responses(
        (status = 201, description = "The link, its URL and token", body = CreatedShareLink),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn create_link(
    _caller: RequireScope<Write>,
    ApiPath(_id): ApiPath<Uuid>,
    ApiJson(_body): ApiJson<CreateLinkRequest>,
) -> ApiResult<(StatusCode, Json<CreatedShareLink>)> {
    Err(ApiError::not_implemented("links.create"))
}

/// Revoke a link; its next use on any node answers 410.
#[utoipa::path(
    delete,
    path = "/v1/links/{linkId}",
    tag = "links",
    operation_id = "revokeLink",
    params(("linkId" = Uuid, Path)),
    responses(
        (status = 204, description = "Revoked"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = ["rustdrive:write"])),
)]
pub(crate) async fn revoke_link(
    _caller: RequireScope<Write>,
    ApiPath(_id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    Err(ApiError::not_implemented("links.revoke"))
}
