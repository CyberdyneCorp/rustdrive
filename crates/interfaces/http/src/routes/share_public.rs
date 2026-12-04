//! Public share-link resolution (owned by W3-LINKS). No bearer token: the token in the path is
//! the credential ([`PublicToken`]), resolved locally, never through the `ReBAC` graph.
//!
//! Unknown tokens answer 404 in the same time as wrong passwords; expired, revoked or exhausted
//! links answer 410 `link_gone`; a password-protected link answers 401 `password_required`
//! until the `Rustdrive-Link-Password` header holds its password; failed attempts are rate
//! limited (429 `rate_limited` with `Retry-After`).

use rustdrive_api_types::links::{PublicContentQuery, PublicShare, PublicShareQuery};

use super::prelude::*;
use crate::auth::PublicToken;

/// Open a share link: the linked node, or a node inside it, with one page of children.
#[utoipa::path(
    get,
    path = "/v1/s/{token}",
    tag = "links",
    operation_id = "openLink",
    params(
        ("token" = String, Path, description = "The link's token"),
        ("rustdrive-link-password" = Option<String>, Header, description = "The link's password, if it has one"),
        PublicShareQuery,
    ),
    responses(
        (status = 200, description = "The node and its children", body = PublicShare),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
)]
pub(crate) async fn open_link(
    _token: PublicToken,
    ApiQuery(_query): ApiQuery<PublicShareQuery>,
) -> ApiResult<Json<PublicShare>> {
    Err(ApiError::not_implemented("links.open"))
}

/// Download a file through a share link; counts against the link's download cap.
#[utoipa::path(
    get,
    path = "/v1/s/{token}/content",
    tag = "links",
    operation_id = "downloadLinkContent",
    params(
        ("token" = String, Path, description = "The link's token"),
        ("rustdrive-link-password" = Option<String>, Header, description = "The link's password, if it has one"),
        PublicContentQuery,
    ),
    responses(
        (status = 200, description = "The file's content", body = Binary, content_type = "application/octet-stream"),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
)]
pub(crate) async fn download_link_content(
    _token: PublicToken,
    ApiQuery(_query): ApiQuery<PublicContentQuery>,
) -> ApiResult<StatusCode> {
    Err(ApiError::not_implemented("links.download"))
}
