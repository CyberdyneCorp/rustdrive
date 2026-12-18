//! Share links (design D-2.6, decision B8).
//!
//! - `manage`: create, list and revoke, for callers with `manage` on the linked node. The
//!   token is returned once, by [`create_link`]; only its SHA-256 is stored, and a password
//!   only as an Argon2id hash.
//! - `public`: what an anonymous holder of the token may do. A link resolves locally, from
//!   its row and the tree, never through the `ReBAC` graph; the one graph check is that the
//!   link's creator still holds `manage` on the linked node. A link reaches its node and the
//!   node's descendants (the ltree path of the target contains the linked node); anything else
//!   is 404 (decision B11).
//! - `guard`: the rate limits and the constant-time failures of the public side.
//! - `password_checks`: the process-wide bound on Argon2id runs.
//!
//! Links never write relationships: they are not part of the graph.

mod guard;
mod manage;
mod password_checks;
mod public;

#[cfg(test)]
mod tests;

use std::time::Duration;

use rustdrive_domain::Rate;

/// The link token type, for interfaces that decode one from a request.
pub use rustdrive_crypto::Token;

pub(crate) use guard::rate_client;
pub use manage::{CreateLink, CreatedLink, create_link, list_links, revoke_link};
pub use password_checks::PasswordChecks;
pub use public::{
    LinkDownload, LinkRequest, OpenedLink, download_through_link, link_offers_thumbnail,
    list_link_children, open_link, thumbnail_through_link, unknown_link,
};

/// The `links` configuration section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkSettings {
    /// Origin of the web app serving `/s/{token}`; link URLs are relative without it.
    pub public_base_url: Option<String>,
    /// Longest lifetime a link may be given, and the lifetime of links created without an
    /// expiry; `None` lets links live until revoked.
    pub max_expiry: Option<Duration>,
    /// Wrong passwords allowed per link and client (an IPv4 address or an IPv6 /64).
    pub password_attempts: Rate,
    /// Wrong passwords allowed per link from every client together.
    pub link_password_attempts: Rate,
    /// Opens of unknown or gone tokens allowed per client.
    pub failed_opens: Rate,
    /// The process-wide bound on Argon2id runs; clones share it.
    pub password_checks: PasswordChecks,
}

impl Default for LinkSettings {
    fn default() -> Self {
        Self {
            public_base_url: None,
            max_expiry: None,
            password_attempts: Rate::per_minute(10),
            link_password_attempts: Rate::per_minute(100),
            failed_opens: Rate::per_minute(30),
            password_checks: PasswordChecks::default(),
        }
    }
}
