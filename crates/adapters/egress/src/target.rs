//! The checks that run before any DNS lookup: the URL parses, uses `https` (or `http` under
//! the development override), carries no user information, and its host is on the tenant
//! allowlist.

use std::net::IpAddr;

use reqwest::Url;
use rustdrive_domain::{BlockClass, EgressAllowlist};
use url::Host;

/// Longest URL the guard accepts.
const MAX_URL_LEN: usize = 8 * 1024;

/// Where a request goes: the parsed URL and its host, before resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    pub url: Url,
    pub host: TargetHost,
}

/// A host name to resolve, or an IP literal to check as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TargetHost {
    Name(String),
    Ip(IpAddr),
}

impl Target {
    /// Parses `url` and applies the scheme, user-information and allowlist rules.
    pub fn parse(
        url: &str,
        allow_http: bool,
        allowlist: &EgressAllowlist,
    ) -> Result<Self, BlockClass> {
        if url.len() > MAX_URL_LEN {
            return Err(BlockClass::Url);
        }
        let url = Url::parse(url).map_err(|_| BlockClass::Url)?;
        match url.scheme() {
            "https" => {}
            "http" if allow_http => {}
            _ => return Err(BlockClass::Scheme),
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(BlockClass::Url);
        }
        // The parser has normalized the host: lower case, punycode, canonical IPv4.
        let (host, name) = match url.host() {
            Some(Host::Domain(name)) => (TargetHost::Name(name.to_owned()), name.to_owned()),
            Some(Host::Ipv4(ip)) => (TargetHost::Ip(IpAddr::V4(ip)), ip.to_string()),
            Some(Host::Ipv6(ip)) => (TargetHost::Ip(IpAddr::V6(ip)), format!("[{ip}]")),
            None => return Err(BlockClass::Url),
        };
        if !allowlist.allows(&name) {
            return Err(BlockClass::NotAllowlisted);
        }
        Ok(Self { url, host })
    }

    /// The port to connect to (443 for `https`, 80 for `http` unless the URL names one).
    pub fn port(&self) -> u16 {
        self.url.port_or_known_default().unwrap_or(443)
    }
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::HostPattern;

    use super::*;

    fn only(entries: &[&str]) -> EgressAllowlist {
        let patterns = entries.iter().map(|e| HostPattern::parse(e).unwrap());
        EgressAllowlist::only(patterns.collect()).unwrap()
    }

    fn class(url: &str) -> BlockClass {
        Target::parse(url, false, &EgressAllowlist::any()).unwrap_err()
    }

    #[test]
    fn ssrf_non_https_urls_are_refused() {
        for url in [
            "http://hooks.example.com/",
            "ftp://hooks.example.com/",
            "file:///etc/passwd",
            "gopher://hooks.example.com/",
            "ws://hooks.example.com/",
        ] {
            assert_eq!(class(url), BlockClass::Scheme, "{url}");
        }
        let http = Target::parse("http://hooks.example.com/", true, &EgressAllowlist::any());
        assert_eq!(http.unwrap().port(), 80, "allowed only by the override");
    }

    #[test]
    fn ssrf_user_information_and_malformed_urls_are_refused() {
        for url in [
            "https://user@hooks.example.com/",
            "https://user:pw@hooks.example.com/",
            "https://:pw@hooks.example.com/",
            "not a url",
            "https://",
            "data:text/plain,hello",
        ] {
            let class = Target::parse(url, false, &EgressAllowlist::any()).unwrap_err();
            assert!(
                matches!(class, BlockClass::Url | BlockClass::Scheme),
                "{url}: {class}"
            );
        }
        let long = format!("https://hooks.example.com/{}", "a".repeat(MAX_URL_LEN));
        assert_eq!(class(&long), BlockClass::Url);
    }

    #[test]
    fn hosts_are_normalized_before_any_check() {
        let any = EgressAllowlist::any();
        let t = Target::parse("https://HOOKS.Example.COM:8443/x?y#z", false, &any).unwrap();
        assert_eq!(t.host, TargetHost::Name("hooks.example.com".into()));
        assert_eq!(t.port(), 8443);
        // Alternative IPv4 spellings become the canonical address, so the range check sees it.
        for odd in ["https://0x7f.1/", "https://2130706433/", "https://127.1/"] {
            let t = Target::parse(odd, false, &any).unwrap();
            assert_eq!(
                t.host,
                TargetHost::Ip("127.0.0.1".parse().unwrap()),
                "{odd}"
            );
        }
        let v6 = Target::parse("https://[::ffff:7f00:1]/", false, &any).unwrap();
        assert_eq!(v6.host, TargetHost::Ip("::ffff:127.0.0.1".parse().unwrap()));
    }

    #[test]
    fn ssrf_hosts_outside_the_allowlist_are_refused() {
        let list = only(&["*.example.com", "api.partner.org"]);
        for ok in ["https://a.example.com/", "https://api.partner.org:444/"] {
            assert!(Target::parse(ok, false, &list).is_ok(), "{ok}");
        }
        for refused in [
            "https://example.com/",
            "https://evil.org/",
            "https://a.example.com.evil.org/",
            "https://203.0.113.5/",
            "https://[2001:db8::1]/",
        ] {
            let class = Target::parse(refused, false, &list).unwrap_err();
            assert_eq!(class, BlockClass::NotAllowlisted, "{refused}");
        }
        let none = only(&[]);
        let class = Target::parse("https://a.example.com/", false, &none).unwrap_err();
        assert_eq!(class, BlockClass::NotAllowlisted);
    }
}
