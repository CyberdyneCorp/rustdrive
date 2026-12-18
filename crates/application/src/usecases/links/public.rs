//! What an anonymous holder of a link token may do: open the link (the linked node or a node
//! inside it), list a folder of it, download a file of it, and view a file's thumbnail when
//! the link has no download cap.
//!
//! Resolution, in order, every step answering before the next one runs:
//!
//! 1. The client is not past its limit of failed opens (429).
//! 2. The token names a link (404) that is not revoked or expired and has downloads left (410).
//! 3. The password, if the link has one (401 `password_required`, 429 past the attempt limit).
//! 4. The linked node is live: not trashed or deleted (410).
//! 5. The link's creator still holds `manage` on it, asked through `AuthzPort` (410; 503 when
//!    the graph cannot answer, never an allow).
//! 6. The requested node is the linked node or one of its live descendants (404).
//!
//! Steps 2, 4 and 5 fail as failed opens when they answer 404 or 410 (see `guard`); a 503 or a
//! database error is returned as it is. Quarantined nodes do not exist for the tree repository,
//! so they are never listed, opened or served.

use std::collections::BTreeSet;
use std::net::IpAddr;

use rustdrive_crypto::Token;
use rustdrive_domain::shard::RoutingKeyKind;
use rustdrive_domain::{
    Access, EventKind, LinkGone, NewEvent, Node, NodeId, NodeKind, ShareLink, TenantId, TokenHash,
};

use super::guard::Guard;
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};
use crate::ports::tree_repo::ChildQuery;
use crate::tenancy::routed_row;
use crate::usecases::Services;
use crate::usecases::download::{self, FileContent, Opened};
use crate::usecases::thumbnails::{self, ThumbnailAnswer};

/// One public request through a link.
#[derive(Debug)]
pub struct LinkRequest {
    pub token: Token,
    /// The `Rustdrive-Link-Password` header.
    pub password: Option<String>,
    /// For rate limits and the download audit entry.
    pub client_ip: Option<IpAddr>,
    /// The node to open; the linked node when `None`.
    pub node: Option<NodeId>,
    /// The tenant the catalog routed the token to (`TenantServices::tenant`); `None` without
    /// a catalog. A link of another tenant answers as an unknown token (T7).
    pub routed_to: Option<TenantId>,
}

/// A file being downloaded through a link: its content and the opened stream.
#[derive(Debug)]
pub struct LinkDownload {
    pub content: FileContent,
    pub opened: Opened,
}

/// A resolved link and the node the request asked for.
#[derive(Debug, Clone)]
pub struct OpenedLink {
    pub link: ShareLink,
    pub node: Node,
}

/// Resolves `req` (see the module docs).
pub async fn open_link(s: &Services, req: &LinkRequest) -> Result<OpenedLink, AppError> {
    let guard = Guard::new(s, req.client_ip);
    guard.require_unblocked().await?;
    let link = match usable_link(s, &req.token, req.routed_to).await {
        Ok(link) => link,
        Err(err) => return Err(guard.failed_open(err).await),
    };
    guard.check_password(&link, req.password.as_deref()).await?;
    let root = match live_root(s, &link).await {
        Ok(root) => root,
        Err(err) => return Err(guard.failed_open(err).await),
    };
    let node = target(s, &link, root, req.node).await?;
    Ok(OpenedLink { link, node })
}

/// The answer to a token no tenant holds in the catalog (phase 8, T7): the 404 of an unknown
/// token, after the same rate limit and padding as every failed open, so it cannot be told
/// from a token a shard does not know. `s` may be any shard's services: it reads no tenant's
/// rows.
pub async fn unknown_link(s: &Services, client_ip: Option<IpAddr>) -> AppError {
    let guard = Guard::new(s, client_ip);
    match guard.require_unblocked().await {
        Ok(()) => guard.failed_open(AppError::not_found()).await,
        Err(limited) => limited,
    }
}

/// One page of the opened node's live children; empty for a file.
pub async fn list_link_children(
    s: &Services,
    opened: &OpenedLink,
    page: &PageRequest,
) -> Result<Page<Node>, AppError> {
    if !opened.node.is_folder() {
        return Ok(Page {
            items: Vec::new(),
            next: None,
        });
    }
    let mut tx = s.uow.begin().await?;
    let children = tx
        .tree()
        .list_children(
            opened.link.tenant,
            opened.node.id,
            &ChildQuery::default(),
            page,
        )
        .await?;
    tx.rollback().await?;
    Ok(children)
}

/// The current content of the requested file, opened as a whole, counted against the link's
/// download cap and audited (`link.downloaded` with the link, node and client address). The
/// content is opened before the download is counted, so a storage failure costs no download.
///
/// Fails like [`open_link`], with `invalid_request` for a folder, and 410 once the cap is
/// reached (also when another download took the last one meanwhile).
pub async fn download_through_link(
    s: &Services,
    req: &LinkRequest,
) -> Result<LinkDownload, AppError> {
    let OpenedLink { link, node } = open_link(s, req).await?;
    if node.kind != NodeKind::File {
        return Err(AppError::invalid("only files have content"));
    }
    let content = download::load(s, link.tenant, node.id, None).await?;
    let opened = download::open(s, &content, None).await?;
    let mut tx = s.uow.begin().await?;
    if !tx
        .share_links()
        .count_download(link.tenant, link.id)
        .await?
    {
        return Err(AppError::link_gone(LinkGone::DownloadCapReached));
    }
    let client = req.client_ip.map(|ip| ip.to_string());
    let event = NewEvent::new(link.tenant, EventKind::LinkDownloaded, None)
        .node(&node)
        .field("link_id", link.id.to_string())
        .field("client_ip", client);
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok(LinkDownload { content, opened })
}

/// `hasThumbnail` of `node` reached through `link`: the link has no download cap and the file
/// offers one (thumbnails TH10).
pub fn link_offers_thumbnail(s: &Services, link: &ShareLink, node: &Node) -> bool {
    link.gives_thumbnails() && s.settings.thumbnails.offers(node)
}

/// The thumbnail of the requested file through a link without a download cap (thumbnails
/// TH10), after the link's own checks. A view neither counts as a download nor writes an audit
/// entry.
///
/// Fails like [`open_link`], with `no_thumbnail` on a link with a download cap, and then like
/// a download (`invalid_request` for a folder, `content_destroyed` after a shred) or a
/// signed-in request for a thumbnail (`no_thumbnail`).
pub async fn thumbnail_through_link(
    s: &Services,
    req: &LinkRequest,
) -> Result<ThumbnailAnswer, AppError> {
    let OpenedLink { link, node } = open_link(s, req).await?;
    if !link.gives_thumbnails() {
        return Err(AppError::no_thumbnail());
    }
    if node.kind != NodeKind::File {
        return Err(AppError::invalid("only files have content"));
    }
    let content = download::load(s, link.tenant, node.id, None).await?;
    thumbnails::answer(s, &content).await
}

/// The link the token names, if it can still be used: 404 unknown, 410 revoked, expired or
/// out of downloads.
async fn usable_link(
    s: &Services,
    token: &Token,
    routed_to: Option<TenantId>,
) -> Result<ShareLink, AppError> {
    let mut tx = s.uow.begin().await?;
    let link = tx
        .share_links()
        .find_by_token(&TokenHash(token.hash()))
        .await?;
    tx.rollback().await?;
    let link = routed_row(link, |l| l.tenant, routed_to, RoutingKeyKind::ShareLink)
        .ok_or_else(AppError::not_found)?;
    link.usable_at(s.clock.now())
        .and_then(|()| link.may_download())
        .map_err(AppError::link_gone)?;
    Ok(link)
}

/// The linked node, while it is live and its creator still manages it.
async fn live_root(s: &Services, link: &ShareLink) -> Result<Node, AppError> {
    let mut tx = s.uow.begin().await?;
    let root = tx.tree().get(link.tenant, link.node).await?;
    tx.rollback().await?;
    let root = root
        .filter(|n| !n.is_trashed())
        .ok_or(AppError::link_gone(LinkGone::NodeGone))?;
    match s.authz.node_access(&creator(link), link.node).await? {
        Some(Access::Manage) => Ok(root),
        _ => Err(AppError::link_gone(LinkGone::CreatorLostAccess)),
    }
}

/// The link's creator as `AuthzPort` sees a caller: their tenant and subject only.
fn creator(link: &ShareLink) -> RequestContext {
    RequestContext {
        install_permissions: std::collections::BTreeSet::new(),
        tenant: link.tenant,
        subject: link.created_by.clone(),
        roles: BTreeSet::new(),
        permissions: BTreeSet::new(),
        scopes: BTreeSet::new(),
        request_id: None,
    }
}

/// The requested node: the root, or a live node whose ancestry contains the root.
async fn target(
    s: &Services,
    link: &ShareLink,
    root: Node,
    wanted: Option<NodeId>,
) -> Result<Node, AppError> {
    let Some(id) = wanted.filter(|id| *id != root.id) else {
        return Ok(root);
    };
    let mut tx = s.uow.begin().await?;
    let node = tx.tree().get(link.tenant, id).await?;
    let mut ancestry = tx.tree().ancestors(link.tenant, id).await?;
    tx.rollback().await?;
    ancestry.push(id);
    match node {
        Some(node) if !node.is_trashed() && link.grant().access_to(&ancestry).is_some() => Ok(node),
        _ => Err(AppError::not_found()),
    }
}
