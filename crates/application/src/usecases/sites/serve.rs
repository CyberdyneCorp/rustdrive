//! Host, slug, snapshot and file lookups for the `sites` role (phase 6, decisions C15 and C16;
//! task 5.3).
//!
//! A request names a slug and a path. [`SiteServer::resolve`] finds the live site of the slug
//! (cached for `sites.cache_seconds`, so an unpublished site stops serving within that delay on
//! every node), then the path in the site's current snapshot:
//!
//! - a file of the snapshot is served;
//! - a directory (the root, or a path with files under it) serves its `index.html`; without
//!   one it is listed when the site enables listings and is 404 otherwise. A listing reads at
//!   most [`MAX_LISTED_FILES`] files under the directory and says so when there are more. A
//!   directory asked
//!   for without its trailing slash is redirected to it, so the index's relative links work;
//! - any other path is 404, or the root `index.html` when the site has the SPA fallback.
//!
//! Only `rustdrive`-target sites in state `published` are served. Files are decrypted and
//! streamed by the download path's segment reader ([`read_range`]): a destroyed blob or KEK is
//! 410 `content_destroyed`, and a segment that fails authentication ends the stream. Snapshots
//! never change, so a file's `ETag` is its snapshot ID and a hash of its path.

use std::collections::{BTreeMap, HashMap};
use std::fmt::{self, Write as _};
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rustdrive_domain::{
    Blob, Site, SitePath, SiteSlug, SiteState, SiteTarget, SnapshotFile, SnapshotId, TenantId,
    Timestamp,
};
use sha2::{Digest, Sha256};

use crate::content::{ContentKeys, Dek, PlainStream, RangeSpec, read_range};
use crate::error::AppError;
use crate::ports::{BlobStore, Clock};
use crate::uow::{Tx, UnitOfWork};
use crate::usecases::Services;

/// Most snapshot files read to list one directory; a listing of a larger directory is marked
/// truncated.
pub const MAX_LISTED_FILES: u32 = 10_000;

/// Most slugs (served or unknown) the lookup cache holds. When it is full, expired entries go
/// first, then unknown slugs, so unknown-slug traffic cannot push out the served sites.
pub const MAX_CACHED_SLUGS: usize = 10_000;

/// What the `sites` role serves for a live site: read from its row, cached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveSite {
    pub tenant: TenantId,
    pub snapshot: SnapshotId,
    pub spa_fallback: bool,
    pub listings: bool,
    /// The site's `Content-Security-Policy`; `sites.default_csp` when `None`.
    pub csp: Option<String>,
}

impl LiveSite {
    /// The site as the `sites` role serves it, if it does: a published `rustdrive` site with a
    /// snapshot.
    pub fn of(site: &Site) -> Option<Self> {
        let served = site.target == SiteTarget::Rustdrive && site.state == SiteState::Published;
        let snapshot = site.current_snapshot.filter(|_| served)?;
        Some(Self {
            tenant: site.tenant,
            snapshot,
            spa_fallback: site.spa_fallback,
            listings: site.listings,
            csp: site.csp.clone(),
        })
    }
}

/// A file of a snapshot, ready to be streamed.
pub struct SiteFile {
    pub file: SnapshotFile,
    blob: Blob,
    dek: Dek,
}

impl SiteFile {
    /// Plaintext size in bytes.
    pub fn size(&self) -> u64 {
        self.blob.size
    }

    /// The strong entity tag (without quotes): the snapshot ID and a hash of the path. A
    /// snapshot's files never change, so the tag changes only with a republish.
    pub fn etag(&self) -> String {
        let digest = Sha256::digest(self.file.path.as_str().as_bytes());
        let mut tag = self.file.snapshot.as_uuid().simple().to_string();
        tag.push('-');
        for byte in &digest[..8] {
            let _ = write!(tag, "{byte:02x}");
        }
        tag
    }

    /// The bytes `range` selects (all of them when `None`); `range_not_satisfiable` when it
    /// selects nothing. Reads no blob storage, so a `HEAD` is answered from metadata alone.
    pub fn select(&self, range: Option<RangeSpec>) -> Result<Range<u64>, AppError> {
        match range {
            Some(spec) => spec.resolve(self.size()),
            None => Ok(0..self.size()),
        }
    }
}

impl fmt::Debug for SiteFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SiteFile")
            .field("file", &self.file)
            .field("blob", &self.blob.id)
            .finish_non_exhaustive()
    }
}

/// One entry of a directory listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListingEntry {
    pub name: String,
    /// A subdirectory rather than a file.
    pub directory: bool,
    /// The file's size; 0 for a directory.
    pub size: u64,
}

/// A directory without an index on a site with listings on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    pub path: SitePath,
    /// Subdirectories first, then files, each by name.
    pub entries: Vec<ListingEntry>,
    /// The directory holds more files than a listing reads: `entries` is incomplete.
    pub truncated: bool,
}

/// What a request resolves to.
#[derive(Debug)]
pub enum Resolved {
    File(Box<SiteFile>),
    Listing(Listing),
    /// A directory asked for without its trailing slash: redirect to `/<path>/`.
    Directory(SitePath),
}

/// A resolved request and the site it belongs to.
#[derive(Debug)]
pub struct Served {
    pub site: LiveSite,
    pub resolved: Resolved,
}

/// Serves published snapshots: the lookups of the `sites` role and its slug cache.
pub struct SiteServer {
    uow: Arc<dyn UnitOfWork>,
    blobs: Arc<dyn BlobStore>,
    keys: ContentKeys,
    clock: Arc<dyn Clock>,
    cache_ttl: Duration,
    cache: Mutex<HashMap<SiteSlug, Cached>>,
    max_listed_files: u32,
    max_cached_slugs: usize,
}

#[derive(Debug, Clone)]
struct Cached {
    site: Option<LiveSite>,
    expires: Timestamp,
}

impl fmt::Debug for SiteServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SiteServer")
            .field("cache_ttl", &self.cache_ttl)
            .finish_non_exhaustive()
    }
}

impl SiteServer {
    /// `cache_ttl` is `sites.cache_seconds`; zero disables the cache.
    pub fn new(
        uow: Arc<dyn UnitOfWork>,
        blobs: Arc<dyn BlobStore>,
        keys: ContentKeys,
        clock: Arc<dyn Clock>,
        cache_ttl: Duration,
    ) -> Self {
        Self {
            uow,
            blobs,
            keys,
            clock,
            cache_ttl,
            cache: Mutex::default(),
            max_listed_files: MAX_LISTED_FILES,
            max_cached_slugs: MAX_CACHED_SLUGS,
        }
    }

    /// Replaces [`MAX_LISTED_FILES`] and [`MAX_CACHED_SLUGS`] (tests).
    #[must_use]
    pub fn with_limits(mut self, max_listed_files: u32, max_cached_slugs: usize) -> Self {
        self.max_listed_files = max_listed_files;
        self.max_cached_slugs = max_cached_slugs;
        self
    }

    /// A server over the ports of `s` (tests and single-process setups).
    pub fn from_services(s: &Services, cache_ttl: Duration) -> Self {
        Self::new(
            s.uow.clone(),
            s.blobs.clone(),
            s.keys.clone(),
            s.clock.clone(),
            cache_ttl,
        )
    }

    /// Resolves `raw_path` (the request path, still percent-encoded) on the site of `slug`.
    ///
    /// `not_found` for an unknown, unpublished or non-`rustdrive` site, a path outside the
    /// snapshot and a directory without an index when listings are off;
    /// `content_destroyed` when the file's key was shredded.
    pub async fn resolve(&self, slug: &str, raw_path: &str) -> Result<Served, AppError> {
        let slug = SiteSlug::parse(slug, &[]).map_err(|_| AppError::not_found())?;
        let path = SitePath::from_request(raw_path).map_err(|_| AppError::not_found())?;
        let site = self
            .live_site(&slug)
            .await?
            .ok_or_else(AppError::not_found)?;
        let mut tx = self.uow.begin().await?;
        let trailing_slash = raw_path
            .split(['?', '#'])
            .next()
            .unwrap_or_default()
            .ends_with('/');
        let resolved = self
            .resolve_path(&mut *tx, &site, &path, trailing_slash)
            .await?;
        Ok(Served { site, resolved })
    }

    /// Streams `range` of `file` (all of it when `None`).
    pub async fn open(
        &self,
        file: &SiteFile,
        range: Option<RangeSpec>,
    ) -> Result<(Range<u64>, PlainStream), AppError> {
        let selected = file.select(range)?;
        let body = read_range(&*self.blobs, &file.blob, &file.dek, selected.clone()).await?;
        Ok((selected, body))
    }

    async fn resolve_path(
        &self,
        tx: &mut dyn Tx,
        site: &LiveSite,
        path: &SitePath,
        trailing_slash: bool,
    ) -> Result<Resolved, AppError> {
        if !path.is_root()
            && let Some(file) = self.file(tx, site, path).await?
        {
            return Ok(Resolved::File(Box::new(file)));
        }
        if is_directory(tx, site, path).await? {
            if !path.is_root() && !trailing_slash {
                return Ok(Resolved::Directory(path.clone()));
            }
            return self.directory(tx, site, path).await;
        }
        let index = SitePath::root().index().map_err(AppError::internal)?;
        match self.file(tx, site, &index).await? {
            Some(file) if site.spa_fallback => Ok(Resolved::File(Box::new(file))),
            _ => Err(AppError::not_found()),
        }
    }

    /// A directory's index, else its listing when the site lists directories.
    async fn directory(
        &self,
        tx: &mut dyn Tx,
        site: &LiveSite,
        path: &SitePath,
    ) -> Result<Resolved, AppError> {
        let index = path.index().map_err(|_| AppError::not_found())?;
        if let Some(file) = self.file(tx, site, &index).await? {
            return Ok(Resolved::File(Box::new(file)));
        }
        if !site.listings {
            return Err(AppError::not_found());
        }
        let limit = self.max_listed_files;
        let mut files = tx
            .site_snapshots()
            .files_under(site.tenant, site.snapshot, path, limit.saturating_add(1))
            .await?;
        let truncated = files.len() > limit as usize;
        files.truncate(limit as usize);
        Ok(Resolved::Listing(Listing {
            path: path.clone(),
            entries: children(path, &files),
            truncated,
        }))
    }

    /// The snapshot's file at `path` with its blob and DEK.
    async fn file(
        &self,
        tx: &mut dyn Tx,
        site: &LiveSite,
        path: &SitePath,
    ) -> Result<Option<SiteFile>, AppError> {
        let Some(file) = tx
            .site_snapshots()
            .file(site.tenant, site.snapshot, path)
            .await?
        else {
            return Ok(None);
        };
        let blob = tx
            .blobs()
            .get(site.tenant, file.blob)
            .await?
            .ok_or_else(|| {
                AppError::internal(format!("blob {} of a site snapshot is missing", file.blob))
            })?;
        let dek = self.keys.dek_for_blob(tx.tenants(), &blob).await?;
        Ok(Some(SiteFile { file, blob, dek }))
    }

    /// The live site of `slug`, from the cache while it is fresh.
    async fn live_site(&self, slug: &SiteSlug) -> Result<Option<LiveSite>, AppError> {
        let now = self.clock.now();
        if let Some(hit) = self.cached(slug, now) {
            return Ok(hit.site);
        }
        let mut tx = self.uow.begin().await?;
        let site = tx.sites().by_slug(slug).await?;
        let live = site.as_ref().and_then(LiveSite::of);
        self.remember(slug, live.clone(), now);
        Ok(live)
    }

    /// The fresh cache entry of `slug` (whose site is `None` for an unknown slug).
    fn cached(&self, slug: &SiteSlug, now: Timestamp) -> Option<Cached> {
        let cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        cache.get(slug).filter(|c| c.expires > now).cloned()
    }

    fn remember(&self, slug: &SiteSlug, site: Option<LiveSite>, now: Timestamp) {
        if self.cache_ttl.is_zero() {
            return;
        }
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        let full = |cache: &HashMap<SiteSlug, Cached>| cache.len() >= self.max_cached_slugs;
        if full(&cache) {
            cache.retain(|_, c| c.expires > now);
        }
        if full(&cache) {
            cache.retain(|_, c| c.site.is_some());
        }
        if full(&cache) {
            cache.clear();
        }
        let expires = now + self.cache_ttl;
        cache.insert(slug.clone(), Cached { site, expires });
    }
}

/// The root, or a path with at least one file under it.
async fn is_directory(tx: &mut dyn Tx, site: &LiveSite, path: &SitePath) -> Result<bool, AppError> {
    if path.is_root() {
        return Ok(true);
    }
    let under = tx
        .site_snapshots()
        .files_under(site.tenant, site.snapshot, path, 1)
        .await?;
    Ok(!under.is_empty())
}

/// The direct children of `dir` among `files` (every file under it): subdirectories first,
/// then files, each by name.
fn children(dir: &SitePath, files: &[SnapshotFile]) -> Vec<ListingEntry> {
    let skip = if dir.is_root() {
        0
    } else {
        dir.as_str().len() + 1
    };
    // Keyed by (is a file, name): the map's order is the listing's order.
    let mut entries: BTreeMap<(bool, &str), u64> = BTreeMap::new();
    for file in files {
        let rest = file.path.as_str().get(skip..).unwrap_or_default();
        match rest.split_once('/') {
            Some((name, _)) => entries.insert((false, name), 0),
            None => entries.insert((true, rest), file.size),
        };
    }
    entries
        .into_iter()
        .map(|((is_file, name), size)| ListingEntry {
            name: name.to_owned(),
            directory: !is_file,
            size,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use rustdrive_domain::{BlobId, NodeId, VersionId};
    use uuid::Uuid;

    use super::*;

    fn file(path: &str, size: u64) -> SnapshotFile {
        SnapshotFile {
            tenant: TenantId::from_uuid(Uuid::from_u128(1)),
            snapshot: SnapshotId::from_uuid(Uuid::from_u128(2)),
            path: SitePath::from_request(path).unwrap(),
            node: NodeId::from_uuid(Uuid::from_u128(3)),
            version: VersionId::from_uuid(Uuid::from_u128(4)),
            blob: BlobId::from_uuid(Uuid::from_u128(5)),
            size,
            mime_type: "text/plain".into(),
        }
    }

    #[test]
    fn listings_name_direct_children_once_directories_first() {
        let files = [
            file("docs/a.txt", 3),
            file("docs/img/x.png", 9),
            file("docs/img/y.png", 9),
            file("docs/b.txt", 4),
        ];
        let docs = SitePath::from_request("/docs").unwrap();
        let names: Vec<(String, bool, u64)> = children(&docs, &files)
            .into_iter()
            .map(|e| (e.name, e.directory, e.size))
            .collect();
        assert_eq!(
            names,
            [
                ("img".into(), true, 0),
                ("a.txt".into(), false, 3),
                ("b.txt".into(), false, 4)
            ]
        );
        let root = children(&SitePath::root(), &files);
        assert_eq!(root.len(), 1);
        assert_eq!(root[0].name, "docs");
    }

    fn slug(name: &str) -> SiteSlug {
        SiteSlug::parse(name, &[]).unwrap()
    }

    fn cached_slugs(server: &SiteServer) -> Vec<String> {
        let cache = server.cache.lock().unwrap();
        let mut slugs: Vec<String> = cache.keys().map(ToString::to_string).collect();
        slugs.sort();
        slugs
    }

    #[test]
    fn a_full_cache_drops_unknown_slugs_before_served_sites() {
        let world = crate::fakes::FakeWorld::new();
        let server =
            SiteServer::from_services(&world.services, Duration::from_secs(30)).with_limits(10, 3);
        let now = world.services.clock.now();
        let live = LiveSite {
            tenant: world.tenant(),
            snapshot: SnapshotId::from_uuid(Uuid::from_u128(9)),
            spa_fallback: false,
            listings: false,
            csp: None,
        };
        server.remember(&slug("blog"), Some(live.clone()), now);
        for name in ["unknown-a", "unknown-b", "unknown-c", "unknown-d"] {
            server.remember(&slug(name), None, now);
        }
        assert_eq!(cached_slugs(&server), ["blog", "unknown-c", "unknown-d"]);

        // Only served sites left: the cache is cleared rather than grown.
        server.remember(&slug("docs"), Some(live.clone()), now);
        server.remember(&slug("shop"), Some(live.clone()), now);
        assert_eq!(cached_slugs(&server), ["blog", "docs", "shop"]);
        server.remember(&slug("wiki"), Some(live), now);
        assert_eq!(cached_slugs(&server), ["wiki"]);
    }
}
