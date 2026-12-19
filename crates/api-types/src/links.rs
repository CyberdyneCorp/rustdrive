//! Share links: management (`/v1/files/{fileId}/links`, `/v1/links/{linkId}`) and public
//! resolution (`/v1/s/{token}`, no bearer token).

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::files::FileKind;

/// What a link lets its holder do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LinkRole {
    View,
    Comment,
    Edit,
}

/// `POST /v1/files/{fileId}/links` (needs `manage`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateLinkRequest {
    pub role: LinkRole,
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub expires_at: Option<OffsetDateTime>,
    /// 1 to 1024 printable ASCII characters (0x20 to 0x7E), with no space at either end, so
    /// the `Rustdrive-Link-Password` header can carry it. Stored as an Argon2id hash; never
    /// returned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_downloads: Option<u32>,
}

/// A share link as its managers see it. The token is never part of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ShareLink {
    pub id: Uuid,
    /// The linked file or folder.
    pub file_id: Uuid,
    pub role: LinkRole,
    #[serde(with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
    pub has_password: bool,
    pub max_downloads: Option<u32>,
    pub downloads: u32,
    pub created_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub revoked_at: Option<OffsetDateTime>,
}

/// The answer to creating a link: the only time its URL and token are returned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreatedShareLink {
    pub link: ShareLink,
    /// `<links.public_base_url>/s/<token>`, or `/s/<token>` without a base URL.
    pub url: String,
    /// 32 random bytes, base64url without padding.
    pub token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ShareLinkList {
    pub links: Vec<ShareLink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

/// `GET /v1/s/{token}`: which node of the linked subtree to show.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct PublicShareQuery {
    /// A node inside the linked subtree; the linked node when absent. Outside it: 404.
    pub node_id: Option<Uuid>,
    /// 1 to 1000, default 100 (folder children).
    pub page_size: Option<u16>,
    pub page_token: Option<String>,
}

/// `GET /v1/s/{token}/content` and `GET /v1/s/{token}/thumbnail`: which file of the linked
/// subtree to download, or to show the thumbnail of.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query, rename_all = "camelCase")]
pub struct PublicContentQuery {
    /// A file inside the linked subtree; the linked file when absent.
    pub node_id: Option<Uuid>,
}

/// A node as an anonymous link holder sees it: no drive, owner or audit fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PublicNode {
    pub id: Uuid,
    pub name: String,
    pub kind: FileKind,
    pub mime_type: Option<String>,
    pub size: u64,
    #[serde(with = "time::serde::rfc3339")]
    pub modified_at: OffsetDateTime,
    /// Whether `GET /v1/s/{token}/thumbnail` may be asked for this node: never on a link with
    /// a download cap.
    #[serde(default)]
    pub has_thumbnail: bool,
}

/// `GET /v1/s/{token}`: the requested node and, for a folder, one page of its children.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PublicShare {
    pub role: LinkRole,
    /// The linked node: the root of everything the link reaches.
    pub root_id: Uuid,
    pub node: PublicNode,
    pub children: Vec<PublicNode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
    /// Downloads left before the link's cap; absent without a cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downloads_left: Option<u32>,
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub expires_at: Option<OffsetDateTime>,
}
