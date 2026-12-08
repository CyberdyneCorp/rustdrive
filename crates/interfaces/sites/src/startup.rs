//! The startup check that the sites and app domains are different registrable domains (task
//! 5.3, decision C16). Browsers share cookies within a registrable domain, so a site on
//! `blog.sites.example.com` could read or set the cookies of `app.example.com`; the role
//! refuses to start instead.

use std::fmt;

use rustdrive_domain::{registrable_domain, shares_registrable_domain, url_host};

/// `sites.domain` shares a registrable domain with the app host configured in `key`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomainClash {
    pub key: String,
    pub host: String,
    pub registrable: String,
}

impl fmt::Display for DomainClash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "sites.domain shares the registrable domain {} with {} ({}): serve sites from \
             another registrable domain, or a site could read the app's cookies",
            self.registrable, self.key, self.host
        )
    }
}

impl std::error::Error for DomainClash {}

/// Checks `sites_domain` against every `(key, url)` of the app's configured URLs and origins.
/// A value without a host (a relative URL) has nothing to compare.
pub fn check<'a>(
    sites_domain: &str,
    app_urls: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<(), DomainClash> {
    for (key, url) in app_urls {
        let Some(host) = url_host(url) else { continue };
        if shares_registrable_domain(sites_domain, &host) {
            return Err(DomainClash {
                key: key.to_owned(),
                registrable: registrable_domain(&host),
                host,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_a_sites_domain_under_the_app_domain() {
        let err = check(
            "sites.example.com",
            [("links.public_base_url", "https://app.example.com")],
        )
        .unwrap_err();
        assert_eq!(err.key, "links.public_base_url");
        assert_eq!(err.registrable, "example.com");
        assert!(err.to_string().contains("links.public_base_url"), "{err}");
    }

    #[test]
    fn accepts_sites_localhost_next_to_localhost() {
        let urls = [
            ("links.public_base_url", "http://localhost:5173"),
            ("api.cors_allowed_origins", "http://127.0.0.1:5173"),
            ("file_requests.public_base_url", "/relative"),
        ];
        assert_eq!(check("sites.localhost", urls), Ok(()));
        assert_eq!(
            check(
                "rustdrive-sites.example",
                [("identity.resource_url", "https://drive.example.com")]
            ),
            Ok(())
        );
    }

    #[test]
    fn public_suffixes_are_respected() {
        assert!(
            check(
                "sites.example.co.uk",
                [("mcp.resource_url", "https://mcp.example.co.uk/mcp")]
            )
            .is_err()
        );
        assert_eq!(
            check(
                "sites.other.co.uk",
                [("mcp.resource_url", "https://mcp.example.co.uk/mcp")]
            ),
            Ok(())
        );
    }
}
