//! `sites.*`: the `sites` role and the limits of published snapshots (phase 6, decisions C15,
//! C16 and C26). `sites.domain` has no default: the role refuses to start without it. Docs
//! and the production sample use the placeholder `rustdrive-sites.example`; development and
//! CI use `sites.localhost`, a different registrable domain from `localhost`.

use std::net::SocketAddr;

use rustdrive_application::usecases::sites::publish::SiteSettings;
use serde::{Deserialize, Serialize};

use super::ConfigError;

const GIB: u64 = 1024 * 1024 * 1024;

/// Unpublish must take effect within 60 s on every node (decision C16).
pub const MAX_CACHE_SECONDS: u64 = 60;

#[derive(Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct SitesConfig {
    pub listen: SocketAddr,
    /// Sites are served at `<slug>.<domain>`; required by the `sites` role.
    pub domain: Option<String>,
    /// How long a node caches slug, site and snapshot lookups.
    pub cache_seconds: u64,
    /// Most files in one IPFS or Arweave snapshot; more is 413.
    pub max_files: u32,
    /// Most bytes in one IPFS or Arweave snapshot; more is 413.
    pub max_total_bytes: u64,
    /// `Content-Security-Policy` of sites that set none.
    pub default_csp: String,
    /// Slugs refused on top of the built-in `www`, `api`, `app`, `admin`, `mail`, `static`.
    pub reserved_slugs: Vec<String>,
}

impl Default for SitesConfig {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([0, 0, 0, 0], 8090)),
            domain: None,
            cache_seconds: 30,
            max_files: 10_000,
            max_total_bytes: GIB,
            default_csp: "default-src 'self'".into(),
            reserved_slugs: Vec::new(),
        }
    }
}

impl SitesConfig {
    /// The settings the `sites` role needs.
    pub fn missing(&self, sites: bool) -> Option<&'static str> {
        (sites && self.domain.is_none()).then_some("sites.domain")
    }

    /// `sites.domain` is a lower-case DNS name of at least two labels, without a port or a
    /// trailing dot; `sites.default_csp` is not blank.
    pub fn ensure_valid(&self) -> Result<(), ConfigError> {
        if let Some(domain) = &self.domain
            && !is_domain(domain)
        {
            return Err(ConfigError::Invalid(
                "sites.domain must be a lower-case DNS name such as rustdrive-sites.example".into(),
            ));
        }
        if self.default_csp.trim().is_empty() {
            return Err(ConfigError::Invalid(
                "sites.default_csp must not be blank".into(),
            ));
        }
        Ok(())
    }

    /// What the publish use cases need, with `arweave.price_margin_percent`.
    pub fn settings(&self, price_margin_percent: u32) -> SiteSettings {
        SiteSettings {
            domain: self.domain.clone(),
            max_files: self.max_files,
            max_total_bytes: self.max_total_bytes,
            reserved_slugs: self.reserved_slugs.clone(),
            price_margin_percent,
        }
    }

    /// The bounds checked at startup, as `(key, value, min, max)`.
    pub fn limits(&self) -> [(&'static str, u64, u64, u64); 3] {
        [
            (
                "sites.cache_seconds",
                self.cache_seconds,
                0,
                MAX_CACHE_SECONDS,
            ),
            ("sites.max_files", self.max_files.into(), 1, 1_000_000),
            ("sites.max_total_bytes", self.max_total_bytes, 1, 100 * GIB),
        ]
    }
}

/// Two or more labels of `a-z`, `0-9` and inner `-`, each 1 to 63 characters.
fn is_domain(domain: &str) -> bool {
    let label = |l: &str| {
        let bytes = l.as_bytes();
        (1..=63).contains(&bytes.len())
            && bytes
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    domain.len() <= 253 && domain.split('.').count() >= 2 && domain.split('.').all(label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sites_domain_is_a_dns_name() {
        for ok in [
            "sites.localhost",
            "rustdrive-sites.example",
            "a.b.example.co.uk",
        ] {
            assert!(is_domain(ok), "{ok}");
        }
        for bad in [
            "localhost",
            "Sites.example",
            "sites.example.",
            "sites.example:8090",
            "-x.example",
            "*.example",
            "",
        ] {
            assert!(!is_domain(bad), "{bad}");
        }
    }
}
