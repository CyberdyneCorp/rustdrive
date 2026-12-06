//! Published sites: immutable snapshots of a folder served as a static website (phase 6,
//! decisions C15 to C19).
//!
//! Publishing is the one path by which plaintext leaves Rustdrive: it needs `drive.site.publish`,
//! `Manage` access to the folder and a redeemed confirmation token. A snapshot lists the live
//! files of the folder at confirmation time and never follows later edits.

use std::fmt;
use std::net::IpAddr;

use crate::Timestamp;
use crate::arweave::ArweaveId;
use crate::error::DomainError;
use crate::ids::{BlobId, NodeId, SiteId, SnapshotId, SubjectId, TenantId, VersionId};
use crate::ipfs::{Cid, IpnsName, wire_enum};
use crate::tenant::KekVersion;

/// A site's subdomain of `sites.domain`: 3 to 63 characters of `a-z`, `0-9` and `-`, starting
/// and ending with a letter or digit (`^[a-z0-9](?:[a-z0-9-]{1,61}[a-z0-9])$`), unique across
/// the installation. The names in [`SiteSlug::RESERVED`] and `sites.reserved_slugs` are refused,
/// and so are IDNA labels (`xn--`), which could spell another name in a browser's address bar.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SiteSlug(String);

impl SiteSlug {
    pub const MIN_CHARS: usize = 3;
    pub const MAX_CHARS: usize = 63;
    /// Names that look like the operator's own services.
    pub const RESERVED: [&'static str; 6] = ["www", "api", "app", "admin", "mail", "static"];

    /// Checks the format and the reserved names (`extra` is `sites.reserved_slugs`).
    pub fn parse(value: impl Into<String>, extra: &[String]) -> Result<Self, DomainError> {
        let value = value.into();
        if !Self::well_formed(&value) {
            return Err(DomainError::InvalidSiteSlug(
                "a slug is 3 to 63 characters of a-z, 0-9 and -, starting and ending with a letter or digit",
            ));
        }
        let reserved = Self::RESERVED.contains(&value.as_str())
            || extra.iter().any(|r| r.eq_ignore_ascii_case(&value));
        if reserved || value.starts_with("xn--") {
            return Err(DomainError::InvalidSiteSlug("this slug is reserved"));
        }
        Ok(Self(value))
    }

    fn well_formed(value: &str) -> bool {
        let bytes = value.as_bytes();
        let allowed = |b: &u8| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-';
        let edge = |b: Option<&u8>| b.is_some_and(|b| *b != b'-');
        (Self::MIN_CHARS..=Self::MAX_CHARS).contains(&bytes.len())
            && bytes.iter().all(allowed)
            && edge(bytes.first())
            && edge(bytes.last())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The host the `sites` role serves the site on: `<slug>.<domain>`.
    pub fn host(&self, sites_domain: &str) -> String {
        format!("{}.{}", self.0, sites_domain.trim_end_matches('.'))
    }
}

impl fmt::Display for SiteSlug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for SiteSlug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SiteSlug({})", self.0)
    }
}

wire_enum! {
    /// Where a site is published.
    SiteTarget {
        /// The `sites` role on `<slug>.<sites.domain>`.
        Rustdrive => "rustdrive",
        /// A UnixFS directory pinned on IPFS behind a per-site IPNS name.
        Ipfs => "ipfs",
        /// Plaintext data items and a path manifest on Arweave: permanent.
        Arweave => "arweave",
    }
}

impl SiteTarget {
    /// Whether the content can never be removed once published.
    pub fn is_permanent(self) -> bool {
        self == SiteTarget::Arweave
    }

    /// Custom domains are accepted for the IPFS target only, through DNSLink (decision C17).
    pub fn accepts_custom_domain(self) -> bool {
        self == SiteTarget::Ipfs
    }
}

wire_enum! {
    /// Where a site stands (`sites.state`).
    SiteState {
        /// `site.build` is queued or running (IPFS and Arweave targets).
        Building => "building",
        Published => "published",
        /// The last build failed; the previous snapshot (if any) is still current.
        Failed => "failed",
        Unpublished => "unpublished",
    }
}

/// A path inside a site, normalised: segments joined by `/`, no leading or trailing slash, the
/// empty path is the site root. Built from a request path by [`SitePath::from_request`] or from
/// node names when a snapshot is taken.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SitePath(String);

impl SitePath {
    /// Longest path in bytes after decoding.
    pub const MAX_BYTES: usize = 1024;
    /// The file served for a directory.
    pub const INDEX: &'static str = "index.html";

    /// The site root.
    pub fn root() -> Self {
        Self(String::new())
    }

    /// Normalises the path of a request (`/docs/a%20b.html`): percent-decodes each segment once
    /// (invalid escapes and non-UTF-8 are refused), drops empty and `.` segments, and refuses
    /// `..`, encoded separators (`%2F`, `%5C`), backslashes and control characters, so a path
    /// can never leave the snapshot or name two files.
    pub fn from_request(raw: &str) -> Result<Self, DomainError> {
        let path = raw.split(['?', '#']).next().unwrap_or_default();
        let mut segments = Vec::new();
        for encoded in path.split('/').filter(|s| !s.is_empty() && *s != ".") {
            segments.push(decode_segment(encoded)?);
        }
        Self::from_segments(segments)
    }

    /// Joins names that are already decoded (snapshot paths from node names).
    pub fn from_segments<S: AsRef<str>>(
        segments: impl IntoIterator<Item = S>,
    ) -> Result<Self, DomainError> {
        let mut joined = String::new();
        for segment in segments {
            let segment = segment.as_ref();
            check_segment(segment)?;
            if !joined.is_empty() {
                joined.push('/');
            }
            joined.push_str(segment);
        }
        if joined.len() > Self::MAX_BYTES {
            return Err(DomainError::InvalidSitePath("the path is too long"));
        }
        Ok(Self(joined))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_root(&self) -> bool {
        self.0.is_empty()
    }

    /// `self/name`.
    pub fn join(&self, name: &str) -> Result<Self, DomainError> {
        let parts = self.segments().chain(std::iter::once(name));
        Self::from_segments(parts)
    }

    /// The directory's index file, `self/index.html`.
    pub fn index(&self) -> Result<Self, DomainError> {
        self.join(Self::INDEX)
    }

    fn segments(&self) -> impl Iterator<Item = &str> {
        self.0.split('/').filter(|s| !s.is_empty())
    }
}

impl fmt::Display for SitePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "/{}", self.0)
    }
}

impl fmt::Debug for SitePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SitePath(/{})", self.0)
    }
}

fn check_segment(segment: &str) -> Result<(), DomainError> {
    if segment.is_empty() || segment == "." || segment == ".." {
        return Err(DomainError::InvalidSitePath(
            "empty, . and .. segments are not allowed",
        ));
    }
    if segment
        .chars()
        .any(|c| c == '/' || c == '\\' || c.is_control())
    {
        return Err(DomainError::InvalidSitePath(
            "separators and control characters are not allowed in a segment",
        ));
    }
    Ok(())
}

fn decode_segment(encoded: &str) -> Result<String, DomainError> {
    let invalid = || DomainError::InvalidSitePath("invalid percent-encoding");
    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = encoded.get(i + 1..i + 3).ok_or_else(invalid)?;
            out.push(u8::from_str_radix(hex, 16).map_err(|_| invalid())?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).map_err(|_| invalid())?;
    check_segment(&decoded)?;
    Ok(decoded)
}

/// The registrable domain of `host` (public suffix list): `app.example.co.uk` →
/// `example.co.uk`. A host that is an IP address or a public suffix itself (`localhost`) is its
/// own registrable domain. Lower-cased, without a trailing dot.
pub fn registrable_domain(host: &str) -> String {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let unbracketed = host.trim_start_matches('[').trim_end_matches(']');
    if unbracketed.parse::<IpAddr>().is_ok() {
        return unbracketed.to_owned();
    }
    psl::domain_str(&host).map_or(host.clone(), str::to_owned)
}

/// The host of an absolute `scheme://[user@]host[:port]/...` URL, lower-cased; `None` when
/// there is none.
pub fn url_host(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if authority.starts_with('[') {
        authority.split_once(']').map(|(h, _)| format!("{h}]"))?
    } else {
        authority.split(':').next()?.to_owned()
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// The sites domain and an app host share a registrable domain: the `sites` role refuses to
/// start, since a site could then read or set the app's cookies (decision C16).
pub fn shares_registrable_domain(sites_domain: &str, app_host: &str) -> bool {
    registrable_domain(sites_domain) == registrable_domain(app_host)
}

/// A published (or once published) site of a folder (`sites`).
#[derive(Clone, PartialEq, Eq)]
pub struct Site {
    pub id: SiteId,
    pub tenant: TenantId,
    pub folder: NodeId,
    pub slug: SiteSlug,
    pub target: SiteTarget,
    pub state: SiteState,
    pub current_snapshot: Option<SnapshotId>,
    /// Serve the root `index.html` for unknown paths.
    pub spa_fallback: bool,
    /// List directories without an index file (off by default).
    pub listings: bool,
    /// `Content-Security-Policy` of the site; `sites.default_csp` when `None`.
    pub csp: Option<String>,
    /// IPFS target only (decision C17).
    pub custom_domain: Option<String>,
    /// IPFS target: the Ed25519 IPNS key, sealed under the tenant KEK (associated data:
    /// tenant, KEK version, site ID; decision C18).
    pub sealed_ipns_key: Option<Vec<u8>>,
    pub ipns_kek_version: Option<KekVersion>,
    pub ipns_name: Option<IpnsName>,
    pub ipfs_root_cid: Option<Cid>,
    pub arweave_manifest_id: Option<ArweaveId>,
    /// Recorded and shown, never registered (decision C19).
    pub arns_name: Option<String>,
    pub published_by: SubjectId,
    pub published_at: Timestamp,
    pub unpublished_at: Option<Timestamp>,
}

impl fmt::Debug for Site {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Site")
            .field("id", &self.id)
            .field("tenant", &self.tenant)
            .field("folder", &self.folder)
            .field("slug", &self.slug)
            .field("target", &self.target)
            .field("state", &self.state)
            .field("current_snapshot", &self.current_snapshot)
            .finish_non_exhaustive()
    }
}

/// One frozen snapshot of a site's folder (`site_snapshots`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteSnapshot {
    pub id: SnapshotId,
    pub tenant: TenantId,
    pub site: SiteId,
    pub file_count: u32,
    pub total_bytes: u64,
    pub created_by: SubjectId,
    pub created_at: Timestamp,
}

/// One file of a snapshot (`site_snapshot_files`). `blob` is what phase 7's blob GC keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotFile {
    pub tenant: TenantId,
    pub snapshot: SnapshotId,
    pub path: SitePath,
    pub node: NodeId,
    pub version: VersionId,
    pub blob: BlobId,
    pub size: u64,
    pub mime_type: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slug(s: &str) -> Result<SiteSlug, DomainError> {
        SiteSlug::parse(s, &["docs".to_owned()])
    }

    #[test]
    fn slugs_follow_the_dns_label_rule() {
        for ok in ["abc", "my-site", "a1b", &"a".repeat(63), "0-0"] {
            assert_eq!(slug(ok).unwrap().as_str(), ok);
        }
        for bad in [
            "ab",
            &"a".repeat(64),
            "-abc",
            "abc-",
            "Abc",
            "a_b",
            "a.b",
            "ábc",
            "",
        ] {
            assert!(
                matches!(slug(bad), Err(DomainError::InvalidSiteSlug(_))),
                "{bad}"
            );
        }
    }

    #[test]
    fn reserved_and_idna_slugs_are_refused() {
        for bad in [
            "www",
            "api",
            "app",
            "admin",
            "mail",
            "static",
            "docs",
            "xn--80ak6aa92e",
        ] {
            assert_eq!(
                slug(bad),
                Err(DomainError::InvalidSiteSlug("this slug is reserved")),
                "{bad}"
            );
        }
        let s = slug("blog").unwrap();
        assert_eq!(s.host("sites.localhost"), "blog.sites.localhost");
        assert_eq!(
            s.host("rustdrive-sites.example."),
            "blog.rustdrive-sites.example"
        );
    }

    #[test]
    fn request_paths_are_normalised() {
        let cases = [
            ("/", ""),
            ("", ""),
            ("/index.html", "index.html"),
            ("//docs/./a%20b.html", "docs/a b.html"),
            ("/docs/", "docs"),
            ("/caf%C3%A9.html?x=1#top", "café.html"),
        ];
        for (raw, normal) in cases {
            assert_eq!(
                SitePath::from_request(raw).unwrap().as_str(),
                normal,
                "{raw}"
            );
        }
        assert!(SitePath::from_request("/").unwrap().is_root());
    }

    #[test]
    fn paths_never_leave_the_snapshot() {
        for bad in [
            "/../etc/passwd",
            "/docs/..",
            "/%2e%2e/secret",
            "/a%2Fb",
            "/a%5Cb",
            "/a\\b",
            "/a%00b",
            "/a%zz",
            "/a%C3",
            "/a%",
        ] {
            assert!(
                matches!(
                    SitePath::from_request(bad),
                    Err(DomainError::InvalidSitePath(_))
                ),
                "{bad}"
            );
        }
        let long = format!("/{}", "a/".repeat(600));
        assert!(SitePath::from_request(&long).is_err());
    }

    #[test]
    fn paths_join_and_find_their_index() {
        let docs = SitePath::from_segments(["docs"]).unwrap();
        assert_eq!(docs.index().unwrap().as_str(), "docs/index.html");
        assert_eq!(SitePath::root().index().unwrap().as_str(), "index.html");
        assert!(docs.join("..").is_err());
        assert_eq!(docs.to_string(), "/docs");
    }

    #[test]
    fn registrable_domains_follow_the_public_suffix_list() {
        assert_eq!(registrable_domain("app.example.com"), "example.com");
        assert_eq!(registrable_domain("a.b.example.co.uk."), "example.co.uk");
        assert_eq!(registrable_domain("sites.localhost"), "sites.localhost");
        assert_eq!(registrable_domain("localhost"), "localhost");
        assert_eq!(registrable_domain("127.0.0.1"), "127.0.0.1");
        assert_eq!(registrable_domain("[::1]"), "::1");
    }

    #[test]
    fn the_sites_domain_must_differ_from_every_app_host() {
        let app = url_host("https://app.example.com/path").unwrap();
        assert!(shares_registrable_domain("sites.example.com", &app));
        let dev = url_host("http://localhost:5173").unwrap();
        assert_eq!(dev, "localhost");
        assert!(!shares_registrable_domain("sites.localhost", &dev));
        assert!(!shares_registrable_domain(
            "rustdrive-sites.example",
            "drive.example.com"
        ));
        assert_eq!(url_host("https://u@[::1]:8443/x").as_deref(), Some("[::1]"));
        assert_eq!(url_host("no-scheme"), None);
    }

    #[test]
    fn targets_say_what_they_allow() {
        assert!(SiteTarget::Arweave.is_permanent());
        assert!(!SiteTarget::Ipfs.is_permanent());
        assert!(SiteTarget::Ipfs.accepts_custom_domain());
        assert!(!SiteTarget::Rustdrive.accepts_custom_domain());
        for s in SiteState::ALL {
            assert_eq!(SiteState::parse(s.as_str()), Some(*s));
        }
    }
}
