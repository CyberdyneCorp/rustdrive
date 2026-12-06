//! Outbound HTTP rules shared by webhooks and hook `http-fetch` (phase 5, decisions C5, C6).
//!
//! The tenant allowlist is checked before any DNS lookup; the address checks after resolution
//! live in the egress adapter (`rustdrive-egress`), because they need the resolver.

use std::fmt;

use crate::error::DomainError;

/// Most entries in a tenant allowlist.
pub const MAX_ALLOWLIST_ENTRIES: usize = 200;

/// Longest host name (RFC 1035).
const MAX_HOST_LEN: usize = 253;

/// An allowlist entry: an exact host name (`api.example.com`) or every subdomain of a suffix
/// (`*.example.com`, which does not match `example.com` itself). Stored lower-case without a
/// trailing dot.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HostPattern(String);

impl HostPattern {
    pub fn parse(value: &str) -> Result<Self, DomainError> {
        let lower = value.trim().trim_end_matches('.').to_ascii_lowercase();
        let host = lower.strip_prefix("*.").unwrap_or(&lower);
        if !valid_host(host) {
            return Err(DomainError::InvalidAllowlist(
                "an entry is a host name or *.suffix",
            ));
        }
        Ok(Self(lower))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether `host` (any case, trailing dot ignored) is allowed by this entry.
    pub fn matches(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        match self.0.strip_prefix("*.") {
            Some(suffix) => host
                .strip_suffix(suffix)
                .is_some_and(|head| head.len() > 1 && head.ends_with('.')),
            None => host == self.0,
        }
    }
}

/// Letters, digits and `-` in dot-separated labels of 1 to 63 characters; no IP literals of
/// IPv6 (brackets and colons are refused), at most 253 characters.
fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= MAX_HOST_LEN
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

impl fmt::Display for HostPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for HostPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HostPattern({:?})", self.0)
    }
}

/// A tenant's egress allowlist: `None` allows every public host, `Some([])` none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EgressAllowlist(Option<Vec<HostPattern>>);

impl EgressAllowlist {
    /// Every public host.
    pub fn any() -> Self {
        Self(None)
    }

    /// Only hosts matching one of `patterns` (none for an empty list).
    pub fn only(patterns: Vec<HostPattern>) -> Result<Self, DomainError> {
        if patterns.len() > MAX_ALLOWLIST_ENTRIES {
            return Err(DomainError::InvalidAllowlist(
                "an allowlist holds at most 200 entries",
            ));
        }
        Ok(Self(Some(patterns)))
    }

    /// Parses the API's `null` or list of entries.
    pub fn parse(entries: Option<&[String]>) -> Result<Self, DomainError> {
        match entries {
            None => Ok(Self::any()),
            Some(list) => {
                let patterns = list
                    .iter()
                    .map(|e| HostPattern::parse(e))
                    .collect::<Result<_, _>>()?;
                Self::only(patterns)
            }
        }
    }

    pub fn patterns(&self) -> Option<&[HostPattern]> {
        self.0.as_deref()
    }

    pub fn allows(&self, host: &str) -> bool {
        self.0
            .as_ref()
            .is_none_or(|list| list.iter().any(|p| p.matches(host)))
    }
}

/// Why the egress client refused a request without sending it. Tenants see only the class,
/// never the resolved addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlockClass {
    /// Not `https://` (and the development override is off).
    Scheme,
    /// The URL is malformed or carries user information.
    Url,
    /// The host is not on the tenant allowlist.
    NotAllowlisted,
    /// A resolved address is private, loopback, link-local, metadata or otherwise reserved.
    PrivateAddress,
    /// The host does not resolve.
    Unresolvable,
}

impl BlockClass {
    pub const ALL: [BlockClass; 5] = [
        BlockClass::Scheme,
        BlockClass::Url,
        BlockClass::NotAllowlisted,
        BlockClass::PrivateAddress,
        BlockClass::Unresolvable,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            BlockClass::Scheme => "scheme",
            BlockClass::Url => "url",
            BlockClass::NotAllowlisted => "not_allowlisted",
            BlockClass::PrivateAddress => "private_address",
            BlockClass::Unresolvable => "unresolvable",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.as_str() == value)
    }
}

impl fmt::Display for BlockClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(s: &str) -> HostPattern {
        HostPattern::parse(s).unwrap()
    }

    #[test]
    fn exact_patterns_match_one_host_in_any_case() {
        let p = pattern("API.Example.com.");
        assert_eq!(p.as_str(), "api.example.com");
        assert!(p.matches("api.example.com") && p.matches("API.EXAMPLE.COM."));
        assert!(!p.matches("example.com") && !p.matches("x.api.example.com"));
    }

    #[test]
    fn wildcards_match_subdomains_but_not_the_suffix_itself() {
        let p = pattern("*.example.com");
        assert!(p.matches("a.example.com") && p.matches("a.b.example.com"));
        assert!(!p.matches("example.com"));
        assert!(!p.matches("badexample.com"), "a label boundary is required");
        assert!(!p.matches(".example.com"));
    }

    #[test]
    fn malformed_patterns_are_refused() {
        for bad in [
            "",
            "*",
            "*.",
            "a..b",
            "-a.com",
            "a-.com",
            "[::1]",
            "a.com:443",
            "a*.com",
            "*.*.com",
            "user@a.com",
        ] {
            assert!(HostPattern::parse(bad).is_err(), "{bad:?}");
        }
        assert!(HostPattern::parse(&"a".repeat(64)).is_err());
    }

    #[test]
    fn allowlists_distinguish_null_from_empty() {
        assert!(EgressAllowlist::any().allows("anything.example"));
        let none = EgressAllowlist::parse(Some(&[])).unwrap();
        assert!(!none.allows("anything.example"));
        let some = EgressAllowlist::parse(Some(&["*.example.com".into()])).unwrap();
        assert!(some.allows("hooks.example.com") && !some.allows("example.org"));
        let too_many = vec!["a.com".to_owned(); MAX_ALLOWLIST_ENTRIES + 1];
        assert!(EgressAllowlist::parse(Some(&too_many)).is_err());
    }

    #[test]
    fn block_classes_round_trip() {
        for class in BlockClass::ALL {
            assert_eq!(BlockClass::parse(class.as_str()), Some(class));
        }
    }
}
