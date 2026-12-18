//! Share links with tenant A's IDs. Managing them needs `manage` on A's node, so every call
//! answers 404; a link's token is a capability that works for anyone holding it, so the
//! public routes are probed with a token that names no link.

use rustdrive_client::types::PageQuery;
use rustdrive_client::types::links::{
    CreateLinkRequest, LinkRole, PublicContentQuery, PublicShareQuery,
};

use super::{Attacker, Case, not_found};
use crate::tenant_a::TenantA;

/// A well-formed public token that resolves to nothing (32 bytes, base64url).
pub(super) const UNKNOWN_TOKEN: &str = "KioqKioqKioqKioqKioqKioqKioqKioqKioqKioqKio";

impl Attacker {
    pub(super) async fn links(&self, a: &TenantA) -> Vec<Case> {
        let c = &self.c;
        let edit = CreateLinkRequest {
            role: LinkRole::Edit,
            expires_at: None,
            password: None,
            max_downloads: None,
        };
        let open = PublicShareQuery {
            node_id: Some(a.file),
            ..PublicShareQuery::default()
        };
        let content = PublicContentQuery {
            node_id: Some(a.file),
        };
        let download = c.download_link_content(UNKNOWN_TOKEN, None, &content).await;
        let thumbnail = c.link_thumbnail(UNKNOWN_TOKEN, None, &content).await;
        vec![
            not_found(
                "listLinks",
                "A's file",
                c.list_links(a.file, &PageQuery::default()).await,
            ),
            not_found("createLink", "A's file", c.create_link(a.file, &edit).await),
            not_found("revokeLink", "A's link", c.revoke_link(a.link).await),
            not_found(
                "openLink",
                "unknown token, A's file",
                c.open_link(UNKNOWN_TOKEN, None, &open).await,
            ),
            not_found(
                "downloadLinkContent",
                "unknown token, A's file",
                download.map(drop),
            ),
            not_found(
                "getLinkThumbnail",
                "unknown token, A's file",
                thumbnail.map(drop),
            ),
        ]
    }
}
