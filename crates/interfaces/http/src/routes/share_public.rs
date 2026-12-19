//! Public share-link resolution (owned by W3-LINKS). No bearer token: the token in the path is
//! the credential ([`PublicToken`]), resolved locally by
//! `rustdrive_application::usecases::links`, never through the `ReBAC` graph.
//!
//! Unknown tokens answer 404 in the same time as wrong passwords; expired, revoked or exhausted
//! links, links to trashed nodes and links whose creator lost `manage` answer 410 `link_gone`;
//! a password-protected link answers 401 `password_required` until the
//! `Rustdrive-Link-Password` header holds its password; failed attempts are rate limited
//! (429 `rate_limited` with `Retry-After`). A node outside the linked subtree answers 404.
//!
//! The token is routed to its tenant's shard through the catalog (phase 8, T7). A token the
//! catalog does not know (never issued, or revoked) answers the 404 of an unknown token after
//! the same failed-open limit and padding; so does a token whose route names another tenant
//! than the link's (the shard re-checks the tenant).

use axum::extract::State;
use axum::http::HeaderValue;
use axum::http::header::{ACCEPT_RANGES, CACHE_CONTROL};
use axum::response::{IntoResponse, Response};
use rustdrive_api_types::files::FileKind;
use rustdrive_api_types::links::{PublicContentQuery, PublicNode, PublicShare, PublicShareQuery};
use rustdrive_application::tenancy::TenantServices;
use rustdrive_application::usecases::links::{
    self as uc, LinkDownload, LinkRequest, OpenedLink, Token,
};
use rustdrive_application::{AppError, Services};
use rustdrive_domain::shard::RoutingKeyKind;
use rustdrive_domain::{Node, NodeId, NodeKind, ShareLink};
use uuid::Uuid;

use super::content::{Interface, counted, respond, version_tag};
use super::files::page_request;
use super::links::role_dto;
use super::prelude::*;
use super::thumbnails::link_answer;
use crate::auth::PublicToken;
use crate::conventions::{PageTokens, QueryBinding};
use crate::state::AppState;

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
    State(app): State<AppState>,
    tokens: PageTokens,
    token: PublicToken,
    ApiQuery(query): ApiQuery<PublicShareQuery>,
) -> ApiResult<Response> {
    let s = &link_services(&app, &token).await?;
    let opened = uc::open_link(s, &link_request(s, token, query.node_id)).await?;
    let tenant = opened.link.tenant;
    let binding = QueryBinding::new("links.open")
        .param("linkId", &opened.link.id.to_string())
        .param("nodeId", &opened.node.id.to_string());
    let now = s.clock.now();
    let after = tokens.verify_opt(tenant, &binding, query.page_token.as_deref(), now)?;
    let page = page_request(after, query.page_size);
    let children = uc::list_link_children(s, &opened, &page).await?;
    let share = PublicShare {
        next_page_token: children
            .next
            .map(|c| tokens.sign(tenant, &binding, &c, now))
            .transpose()?,
        children: children
            .items
            .iter()
            .map(|node| public_node(s, &opened.link, node))
            .collect(),
        ..share_dto(s, &opened)
    };
    let mut response = Json(share).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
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
    State(app): State<AppState>,
    token: PublicToken,
    ApiQuery(query): ApiQuery<PublicContentQuery>,
) -> ApiResult<Response> {
    let s = &link_services(&app, &token).await?;
    let LinkDownload { content, opened } =
        uc::download_through_link(s, &link_request(s, token, query.node_id)).await?;
    let body = axum::body::Body::from_stream(counted(Interface::Share, opened.body));
    let tag = version_tag(&content.version);
    let mut response = respond(&content, &opened.selection, body, &tag);
    // No ranges through links (a resumed download would count again), and no caching.
    let headers = response.headers_mut();
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("none"));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// View a file's thumbnail through a share link without a download cap.
///
/// The link's own checks apply as for a download (password, expiry, subtree, the creator's
/// access). A link with a download cap shows none: 404 `no_thumbnail`. A view neither counts as
/// a download nor writes an audit entry. 202 with `Retry-After` while it is being made; never
/// stored by caches.
#[utoipa::path(
    get,
    path = "/v1/s/{token}/thumbnail",
    tag = "links",
    operation_id = "getLinkThumbnail",
    params(
        ("token" = String, Path, description = "The link's token"),
        ("rustdrive-link-password" = Option<String>, Header, description = "The link's password, if it has one"),
        PublicContentQuery,
    ),
    responses(
        (status = 200, description = "The thumbnail", body = Binary, content_type = "image/jpeg"),
        (status = 202, description = "Being made: ask again after `Retry-After` seconds",
            headers(("Retry-After" = u32, description = "Seconds to wait"))),
        (status = "default", description = "Error", body = Problem, content_type = "application/problem+json"),
    ),
)]
pub(crate) async fn link_thumbnail(
    State(app): State<AppState>,
    token: PublicToken,
    ApiQuery(query): ApiQuery<PublicContentQuery>,
) -> ApiResult<Response> {
    let s = &link_services(&app, &token).await?;
    let answer = uc::thumbnail_through_link(s, &link_request(s, token, query.node_id)).await?;
    link_answer(s, answer).await
}

/// The services of the shard holding the link, or the answer to an unknown token.
async fn link_services(app: &AppState, token: &PublicToken) -> Result<TenantServices, AppError> {
    match app
        .route_token(RoutingKeyKind::ShareLink, token.secret())
        .await?
    {
        Some(services) => Ok(services),
        None => Err(uc::unknown_link(&app.router.keyless(), token.client_ip).await),
    }
}

/// The request through the link, bound to the tenant `s` was routed to (the shard re-checks
/// the link's tenant, T7).
fn link_request(s: &TenantServices, token: PublicToken, node: Option<Uuid>) -> LinkRequest {
    LinkRequest {
        token: Token::from_bytes(*token.secret()),
        password: token.password,
        client_ip: token.client_ip,
        node: node.map(NodeId::from_uuid),
        routed_to: s.tenant(),
    }
}

/// The share without its children.
fn share_dto(s: &Services, opened: &OpenedLink) -> PublicShare {
    let link = &opened.link;
    PublicShare {
        role: role_dto(link.role),
        root_id: link.node.as_uuid(),
        node: public_node(s, link, &opened.node),
        children: Vec::new(),
        next_page_token: None,
        downloads_left: link
            .max_downloads
            .map(|cap| cap.saturating_sub(link.downloads)),
        expires_at: link.expires_at,
    }
}

fn public_node(s: &Services, link: &ShareLink, node: &Node) -> PublicNode {
    PublicNode {
        id: node.id.as_uuid(),
        name: node.name.as_str().to_owned(),
        kind: match node.kind {
            NodeKind::File => FileKind::File,
            NodeKind::Folder => FileKind::Folder,
            NodeKind::Shortcut { .. } => FileKind::Shortcut,
        },
        mime_type: node.mime_type.clone(),
        size: node.size,
        modified_at: node.updated_at,
        has_thumbnail: uc::link_offers_thumbnail(s, link, node),
    }
}
