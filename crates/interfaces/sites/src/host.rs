//! Host to slug (task 5.3): a site is served only at `<slug>.<sites.domain>`; slug to shard
//! (phase 8, T7): [`SiteShards`] picks the server of the shard whose tenant holds the slug.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::http::header::HOST;
use axum::http::{HeaderMap, Uri};
use rustdrive_application::AppError;
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::usecases::sites::serve::SiteServer;
use rustdrive_domain::shard::{RoutingKeyKind, ShardId};

/// The site servers of the shards this node serves, and how a slug finds its shard.
///
/// With a router the slug is looked up in the catalog's routing keys through the router's
/// directory, which must be the placement cache (`DirectoryCache`, T6): every page view
/// resolves its host. The chosen shard's server re-checks the slug, so a stale route answers
/// the 404 of an unknown site.
#[derive(Debug, Clone)]
pub struct SiteShards {
    servers: Arc<BTreeMap<ShardId, Arc<SiteServer>>>,
    /// `None`: one server answers every slug.
    router: Option<Arc<TenantRouter>>,
}

impl From<SiteServer> for SiteShards {
    /// One server for every slug (a single-database installation).
    fn from(server: SiteServer) -> Self {
        Self {
            servers: Arc::new(BTreeMap::from([(ShardId::single(), Arc::new(server))])),
            router: None,
        }
    }
}

impl SiteShards {
    /// A server per shard, chosen by routing the slug through `router`.
    pub fn routed(
        router: Arc<TenantRouter>,
        servers: impl IntoIterator<Item = (ShardId, SiteServer)>,
    ) -> Self {
        let servers = servers.into_iter().map(|(id, s)| (id, Arc::new(s)));
        Self {
            servers: Arc::new(servers.collect()),
            router: Some(router),
        }
    }

    /// The server of `slug`'s shard; `None` for a slug no tenant holds. 503
    /// `shard_unavailable` when the shard is not served here.
    pub async fn server(&self, slug: &str) -> Result<Option<Arc<SiteServer>>, AppError> {
        let Some(router) = &self.router else {
            return Ok(self.servers.values().next().cloned());
        };
        let Some(routed) = router.route(RoutingKeyKind::SiteSlug, slug).await? else {
            return Ok(None);
        };
        let server = self.servers.get(routed.shard()).cloned();
        server.map(Some).ok_or_else(AppError::shard_unavailable)
    }
}

/// What a request's host names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// `<label>.<sites.domain>`: the label, to be checked as a slug.
    Site(String),
    /// `sites.domain` itself: a fixed page.
    Apex,
    /// Any other host, or none: 404.
    Unknown,
}

/// The host of the request: the URI's authority (HTTP/2), else the `Host` header.
pub fn request_host<'a>(uri: &'a Uri, headers: &'a HeaderMap) -> Option<&'a str> {
    uri.host().or_else(|| headers.get(HOST)?.to_str().ok())
}

/// Classifies `host` (with or without a port) against `domain` (lower case, no trailing dot).
/// Only one label may precede the domain: `a.b.<domain>` is unknown.
pub fn classify(host: Option<&str>, domain: &str) -> Target {
    let Some(host) = host.map(without_port) else {
        return Target::Unknown;
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host == domain {
        return Target::Apex;
    }
    let label = host
        .strip_suffix(domain)
        .and_then(|rest| rest.strip_suffix('.'));
    match label {
        Some(label) if !label.is_empty() && !label.contains('.') => Target::Site(label.to_owned()),
        _ => Target::Unknown,
    }
}

/// `host[:port]` without the port; an IPv6 literal is returned whole (it never matches).
fn without_port(host: &str) -> &str {
    if host.starts_with('[') {
        return host;
    }
    host.split_once(':').map_or(host, |(name, _)| name)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOMAIN: &str = "sites.localhost";

    #[test]
    fn only_one_label_under_the_domain_is_a_site() {
        let site = |s: &str| Target::Site(s.into());
        let cases = [
            (Some("blog.sites.localhost"), site("blog")),
            (Some("Blog.Sites.Localhost:8090"), site("blog")),
            (Some("blog.sites.localhost."), site("blog")),
            (Some("sites.localhost"), Target::Apex),
            (Some("sites.localhost:8090"), Target::Apex),
            (Some("a.blog.sites.localhost"), Target::Unknown),
            (Some(".sites.localhost"), Target::Unknown),
            (Some("blogsites.localhost"), Target::Unknown),
            (Some("blog.example.com"), Target::Unknown),
            (Some("[::1]:8090"), Target::Unknown),
            (Some(""), Target::Unknown),
            (None, Target::Unknown),
        ];
        for (host, expected) in cases {
            assert_eq!(classify(host, DOMAIN), expected, "{host:?}");
        }
    }

    #[test]
    fn the_authority_wins_over_the_host_header() {
        let mut headers = HeaderMap::new();
        headers.insert(HOST, "blog.sites.localhost".parse().unwrap());
        let relative: Uri = "/index.html".parse().unwrap();
        assert_eq!(
            request_host(&relative, &headers),
            Some("blog.sites.localhost")
        );
        let absolute: Uri = "http://docs.sites.localhost/x".parse().unwrap();
        assert_eq!(
            request_host(&absolute, &headers),
            Some("docs.sites.localhost")
        );
        assert_eq!(request_host(&relative, &HeaderMap::new()), None);
    }
}
