//! Host to slug (task 5.3): a site is served only at `<slug>.<sites.domain>`.

use axum::http::header::HOST;
use axum::http::{HeaderMap, Uri};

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
