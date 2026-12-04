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
//!
//! Links never write relationships: they are not part of the graph.

mod guard;
mod manage;
mod public;

#[cfg(test)]
mod tests;

use std::time::Duration;

use rustdrive_domain::Rate;

/// The link token type, for interfaces that decode one from a request.
pub use rustdrive_crypto::Token;

pub use manage::{CreateLink, CreatedLink, create_link, list_links, revoke_link};
pub use public::{LinkRequest, OpenedLink, download_through_link, list_link_children, open_link};

/// The `links` configuration section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkSettings {
    /// Origin of the web app serving `/s/{token}`; link URLs are relative without it.
    pub public_base_url: Option<String>,
    /// Longest lifetime a link may be given, and the lifetime of links created without an
    /// expiry; `None` lets links live until revoked.
    pub max_expiry: Option<Duration>,
    /// Wrong passwords allowed per link and client address.
    pub password_attempts: Rate,
    /// Opens of unknown or gone tokens allowed per client address.
    pub failed_opens: Rate,
}

impl Default for LinkSettings {
    fn default() -> Self {
        Self {
            public_base_url: None,
            max_expiry: None,
            password_attempts: Rate::per_minute(10),
            failed_opens: Rate::per_minute(30),
        }
    }
}
