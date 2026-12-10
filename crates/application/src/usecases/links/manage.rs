//! Creating, listing and revoking share links: every operation needs `manage` on the linked
//! node (403 with `read`, 404 without).
//!
//! With a catalog (phase 8, T7) a link's token hash is reserved there before the link is
//! stored, so any node can route its token, and released once the link is revoked: a revoked
//! token then answers as an unknown one.

use std::fmt;

use rustdrive_crypto::Token;
use rustdrive_domain::shard::RoutingKeyKind;
use rustdrive_domain::{
    Access, DomainError, EventKind, LinkId, LinkRole, NewEvent, Node, NodeId, Scope, ShareLink,
    Timestamp, TokenHash,
};
use time::format_description::well_known::Rfc3339;

use super::LinkSettings;
use crate::context::RequestContext;
use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};
use crate::tenancy::token_key;
use crate::usecases::{Services, access};

/// Longest password accepted, in bytes; Argon2id's cost grows with it.
const MAX_PASSWORD_BYTES: usize = 1024;

/// A new link on `node`.
#[derive(Clone)]
pub struct CreateLink {
    pub node: NodeId,
    pub role: LinkRole,
    /// Must be in the future; defaults to `links.max_expiry_days` from now when that is set.
    pub expires_at: Option<Timestamp>,
    pub password: Option<String>,
    /// At least 1.
    pub max_downloads: Option<u32>,
}

impl fmt::Debug for CreateLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateLink")
            .field("node", &self.node)
            .field("role", &self.role)
            .field("expires_at", &self.expires_at)
            .field("has_password", &self.password.is_some())
            .field("max_downloads", &self.max_downloads)
            .finish()
    }
}

/// A created link with the only copy of its token.
#[derive(Clone)]
pub struct CreatedLink {
    pub link: ShareLink,
    /// Base64url, 43 characters.
    pub token: String,
    /// `<links.public_base_url>/s/<token>`, or `/s/<token>` without a base URL.
    pub url: String,
}

impl fmt::Debug for CreatedLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreatedLink")
            .field("link", &self.link)
            .finish_non_exhaustive()
    }
}

/// Creates a link and writes `link.created`.
///
/// Fails with `invalid_request` for an expiry in the past or beyond `links.max_expiry_days`,
/// a password that is not 1 to 1024 visible ASCII characters (see [`checked_password`]), or a
/// download cap of 0; `conflict` for a trashed node.
pub async fn create_link(
    s: &Services,
    ctx: &RequestContext,
    cmd: CreateLink,
) -> Result<CreatedLink, AppError> {
    ctx.require_scope(Scope::Write)?;
    access::authorize_node(s, ctx, cmd.node, Access::Manage).await?;
    let now = s.clock.now();
    let expires_at = expiry(&s.settings.links, cmd.expires_at, now)?;
    if cmd.max_downloads == Some(0) {
        return Err(AppError::invalid("maxDownloads must be at least 1"));
    }
    let password_hash = match cmd.password {
        Some(password) => {
            let checks = &s.settings.links.password_checks;
            Some(checks.hash(checked_password(password)?).await?)
        }
        None => None,
    };
    let token = Token::generate().map_err(AppError::internal)?;
    let token_hash = TokenHash(token.hash());
    let key = token_key(&token_hash);
    let store = async {
        let mut tx = s.uow.begin().await?;
        let node = live_node(tx.tree().get(ctx.tenant, cmd.node).await?)?;
        let link = ShareLink {
            id: LinkId::from_uuid(s.ids.next()),
            tenant: ctx.tenant,
            drive: node.drive,
            node: node.id,
            role: cmd.role,
            token_hash,
            password_hash,
            expires_at,
            max_downloads: cmd.max_downloads,
            downloads: 0,
            created_by: ctx.subject.clone(),
            created_at: now,
            revoked_at: None,
        };
        tx.share_links().insert(&link).await?;
        tx.events()
            .append(&created_event(ctx, &node, &link))
            .await?;
        tx.commit().await?;
        Ok(link)
    };
    let link = s
        .routes
        .reserved(RoutingKeyKind::ShareLink, &key, ctx.tenant, store)
        .await?;
    Ok(CreatedLink {
        url: url(&s.settings.links, &token),
        token: token.encode(),
        link,
    })
}

/// One page of `node`'s links, newest first, revoked ones included.
pub async fn list_links(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
    page: &PageRequest,
) -> Result<Page<ShareLink>, AppError> {
    ctx.require_scope(Scope::Read)?;
    access::authorize_node(s, ctx, node, Access::Manage).await?;
    let mut tx = s.uow.begin().await?;
    let links = tx
        .share_links()
        .list_for_node(ctx.tenant, node, page)
        .await?;
    tx.rollback().await?;
    Ok(links)
}

/// Revokes a link; its next use answers 410 on every node, or the 404 of an unknown token once
/// a catalog routes tokens (its routing key is released). Revoking a revoked link changes
/// nothing but releases the key again. Writes `link.revoked`.
pub async fn revoke_link(s: &Services, ctx: &RequestContext, id: LinkId) -> Result<(), AppError> {
    ctx.require_scope(Scope::Write)?;
    let mut tx = s.uow.begin().await?;
    let link = tx.share_links().get(ctx.tenant, id).await?;
    tx.rollback().await?;
    let link = link.ok_or_else(AppError::not_found)?;
    access::authorize_node(s, ctx, link.node, Access::Manage).await?;
    let mut tx = s.uow.begin().await?;
    if tx
        .share_links()
        .revoke(ctx.tenant, id, s.clock.now())
        .await?
    {
        let event = NewEvent::new(
            ctx.tenant,
            EventKind::LinkRevoked,
            Some(ctx.subject.clone()),
        )
        .drive(link.drive)
        .node_id(link.node)
        .field("link_id", id.to_string());
        tx.events().append(&event).await?;
    }
    tx.commit().await?;
    let key = token_key(&link.token_hash);
    s.routes
        .release(RoutingKeyKind::ShareLink, &key, ctx.tenant)
        .await;
    Ok(())
}

/// The stored expiry: the requested one if allowed, else the longest allowed.
fn expiry(
    settings: &LinkSettings,
    requested: Option<Timestamp>,
    now: Timestamp,
) -> Result<Option<Timestamp>, AppError> {
    let latest = settings
        .max_expiry
        .map(|max| {
            time::Duration::try_from(max)
                .ok()
                .and_then(|max| now.checked_add(max))
                .ok_or_else(|| AppError::internal("links.max_expiry_days is out of range"))
        })
        .transpose()?;
    match (requested, latest) {
        (Some(at), _) if at <= now => Err(AppError::invalid("expiresAt must be in the future")),
        (Some(at), Some(latest)) if at > latest => Err(AppError::invalid(
            "expiresAt is later than links may live (links.max_expiry_days)",
        )),
        (Some(at), _) => Ok(Some(at)),
        (None, latest) => Ok(latest),
    }
}

/// A password the `Rustdrive-Link-Password` header can carry back unchanged: 1 to 1024
/// printable ASCII characters (spaces allowed inside), with no space at either end. Header
/// values are not reliably UTF-8 (browsers send ISO-8859-1, servers reject other bytes) and
/// lose spaces at their ends, so any other password could never be presented.
fn checked_password(password: String) -> Result<String, AppError> {
    let printable = password.bytes().all(|b| matches!(b, b' '..=b'~'));
    let trimmed = !password.starts_with(' ') && !password.ends_with(' ');
    if password.is_empty() || password.len() > MAX_PASSWORD_BYTES || !printable || !trimmed {
        return Err(AppError::invalid(
            "a link password has 1 to 1024 printable ASCII characters, \
             with no space at either end",
        ));
    }
    Ok(password)
}

fn live_node(node: Option<Node>) -> Result<Node, AppError> {
    let node = node.ok_or_else(AppError::not_found)?;
    if node.is_trashed() {
        return Err(DomainError::TrashState.into());
    }
    Ok(node)
}

fn url(settings: &LinkSettings, token: &Token) -> String {
    let base = settings.public_base_url.as_deref().unwrap_or("");
    format!("{}/s/{}", base.trim_end_matches('/'), token.encode())
}

fn created_event(ctx: &RequestContext, node: &Node, link: &ShareLink) -> NewEvent {
    let expires_at = link.expires_at.and_then(|at| at.format(&Rfc3339).ok());
    NewEvent::new(
        ctx.tenant,
        EventKind::LinkCreated,
        Some(ctx.subject.clone()),
    )
    .node(node)
    .field("link_id", link.id.to_string())
    .field("role", link.role.as_str())
    .field("has_password", link.has_password())
    .field("expires_at", expires_at)
    .field("max_downloads", link.max_downloads)
}
