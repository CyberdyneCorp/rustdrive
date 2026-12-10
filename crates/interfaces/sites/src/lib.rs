//! The `sites` role (phase 6, decisions C15 and C16; task 5.3): published folder snapshots
//! served at `<slug>.<sites.domain>`, a different registrable domain from the app.
//!
//! - [`host`]: `Host` → slug (anything but `<slug>.<sites.domain>` is 404, the apex a fixed
//!   page), and slug → the server of the shard holding it ([`host::SiteShards`]).
//! - [`headers`]: the response headers every answer carries: no `Set-Cookie` ever, the site's
//!   `Content-Security-Policy`, `X-Content-Type-Options: nosniff`, `Referrer-Policy:
//!   no-referrer`, `Cross-Origin-Resource-Policy: same-site`.
//! - [`serve`]: the handler over `rustdrive_application::usecases::sites::serve` (slug → site →
//!   current snapshot → path, cached for `sites.cache_seconds`; files decrypted and streamed by
//!   the download path's reader), with `ETag`, `If-None-Match` and single byte ranges.
//! - [`range`]: the `Range` and `If-Range` headers, as the download path reads them.
//! - [`startup`]: the refusal to start when `sites.domain` shares a registrable domain with an
//!   app host (public suffix list).

pub mod headers;
pub mod host;
pub mod range;
pub mod serve;
pub mod startup;

use std::sync::Arc;

use axum::Router;
use axum::http::HeaderValue;
use axum::middleware;

use crate::host::SiteShards;

/// What the handlers share.
#[derive(Debug, Clone)]
pub struct SitesState {
    pub(crate) sites: SiteShards,
    /// `sites.domain`, lower case, without a trailing dot.
    pub(crate) domain: Arc<str>,
    /// `sites.default_csp`.
    pub(crate) default_csp: HeaderValue,
}

/// `sites.default_csp` is not a valid header value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidCsp;

impl std::fmt::Display for InvalidCsp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("sites.default_csp is not a valid header value")
    }
}

impl std::error::Error for InvalidCsp {}

impl SitesState {
    /// `sites` is one `SiteServer`, or a server per shard ([`SiteShards::routed`]).
    pub fn new(
        sites: impl Into<SiteShards>,
        domain: &str,
        default_csp: &str,
    ) -> Result<Self, InvalidCsp> {
        let default_csp = HeaderValue::from_str(default_csp).map_err(|_| InvalidCsp)?;
        let domain = domain.trim_end_matches('.').to_ascii_lowercase();
        Ok(Self {
            sites: sites.into(),
            domain: domain.into(),
            default_csp,
        })
    }
}

/// The router of the `sites` role: `extra` (the health routes) first, every other request a
/// site request; the security headers on every response.
pub fn router(state: SitesState, extra: Router) -> Router {
    let csp = state.default_csp.clone();
    let sites = Router::new().fallback(serve::handle).with_state(state);
    extra
        .merge(sites)
        .layer(middleware::from_fn_with_state(csp, headers::secure))
}
