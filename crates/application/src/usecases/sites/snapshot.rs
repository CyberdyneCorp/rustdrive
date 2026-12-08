//! Snapshots of a folder's live files, with limits (W2-SITES-CORE, task 5.10; decision C15).
//!
//! A snapshot walks the folder's subtree (parents before children) and keeps every live file
//! with a current version, at the path its names spell below the folder. Trashed files,
//! shortcuts, files without a version and files whose path cannot be served (a name a URL path
//! cannot carry, or a folder that was itself left out) are skipped and counted. Quarantined
//! files do not exist for the tree (decision B9) and infected ones are deleted by their scan,
//! so neither can ever reach a snapshot. The IPFS and Arweave targets stop at
//! `sites.max_files` and `sites.max_total_bytes` with 413.

use std::collections::HashMap;

use rustdrive_domain::{
    BlobId, Node, NodeId, NodeKind, SitePath, SiteTarget, SnapshotFile, SnapshotId, TenantId,
    VersionId,
};

use crate::error::{AppError, ErrorCode};
use crate::ports::page::PageRequest;
use crate::uow::Tx;

/// Nodes read per page of the subtree walk.
const PAGE: u16 = 1000;

/// The bounds of one snapshot; `None` fields are unbounded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SnapshotLimits {
    pub max_files: Option<u32>,
    pub max_total_bytes: Option<u64>,
}

impl SnapshotLimits {
    /// `sites.max_files` and `sites.max_total_bytes` bound the IPFS and Arweave targets; the
    /// Rustdrive target serves the snapshot rows themselves and has no bound (decision C15).
    pub fn for_target(target: SiteTarget, max_files: u32, max_total_bytes: u64) -> Self {
        match target {
            SiteTarget::Rustdrive => Self::default(),
            SiteTarget::Ipfs | SiteTarget::Arweave => Self {
                max_files: Some(max_files),
                max_total_bytes: Some(max_total_bytes),
            },
        }
    }

    fn check(&self, files: usize, bytes: u64) -> Result<(), AppError> {
        if self
            .max_files
            .is_some_and(|max| files > usize::try_from(max).unwrap_or(usize::MAX))
        {
            return Err(AppError::new(
                ErrorCode::PayloadTooLarge,
                "the folder has more files than a site of this target may hold (sites.max_files)",
            ));
        }
        if self.max_total_bytes.is_some_and(|max| bytes > max) {
            return Err(AppError::new(
                ErrorCode::PayloadTooLarge,
                "the folder holds more bytes than a site of this target may hold \
                 (sites.max_total_bytes)",
            ));
        }
        Ok(())
    }
}

/// One file a snapshot will hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedFile {
    pub path: SitePath,
    pub node: NodeId,
    pub version: VersionId,
    pub blob: BlobId,
    pub size: u64,
    pub mime_type: String,
}

/// What a snapshot of a folder holds, as computed for a preview or a confirmation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SnapshotPlan {
    /// By path.
    pub files: Vec<PlannedFile>,
    pub total_bytes: u64,
    /// Trashed files, shortcuts and files that cannot be served, left out.
    pub skipped: u32,
}

impl SnapshotPlan {
    pub fn file_count(&self) -> u32 {
        u32::try_from(self.files.len()).unwrap_or(u32::MAX)
    }

    /// The rows of snapshot `snapshot`.
    pub fn rows(&self, tenant: TenantId, snapshot: SnapshotId) -> Vec<SnapshotFile> {
        self.files
            .iter()
            .map(|f| SnapshotFile {
                tenant,
                snapshot,
                path: f.path.clone(),
                node: f.node,
                version: f.version,
                blob: f.blob,
                size: f.size,
                mime_type: f.mime_type.clone(),
            })
            .collect()
    }
}

/// Walks `folder`'s subtree in `tx` and plans its snapshot within `limits`.
pub async fn plan_snapshot(
    tx: &mut dyn Tx,
    folder: &Node,
    limits: SnapshotLimits,
) -> Result<SnapshotPlan, AppError> {
    let mut walk = Walk::new(folder.id);
    let mut page = PageRequest::first(PAGE);
    loop {
        let nodes = tx
            .tree()
            .list_subtree(folder.tenant, folder.id, &page)
            .await?;
        for node in &nodes.items {
            walk.visit(tx, node).await?;
            limits.check(walk.plan.files.len(), walk.plan.total_bytes)?;
        }
        match nodes.next {
            Some(cursor) => page = PageRequest::after(cursor, PAGE),
            None => break,
        }
    }
    let mut plan = walk.plan;
    plan.files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(plan)
}

/// The walk's state: the path of every folder kept so far, and the plan.
struct Walk {
    folders: HashMap<NodeId, SitePath>,
    plan: SnapshotPlan,
}

impl Walk {
    fn new(root: NodeId) -> Self {
        Self {
            folders: HashMap::from([(root, SitePath::root())]),
            plan: SnapshotPlan::default(),
        }
    }

    /// The node's path when it is live and below a kept folder.
    fn path_of(&self, node: &Node) -> Option<SitePath> {
        if node.is_trashed() {
            return None;
        }
        let parent = self.folders.get(&node.parent?)?;
        parent.join(node.name.as_str()).ok()
    }

    async fn visit(&mut self, tx: &mut dyn Tx, node: &Node) -> Result<(), AppError> {
        let path = self.path_of(node);
        match (&node.kind, path) {
            (NodeKind::Folder, Some(path)) => {
                self.folders.insert(node.id, path);
            }
            (NodeKind::Folder, None) => {}
            (NodeKind::File, Some(path)) => match planned(tx, node, path).await? {
                Some(file) => {
                    self.plan.total_bytes = self.plan.total_bytes.saturating_add(file.size);
                    self.plan.files.push(file);
                }
                None => self.skip(),
            },
            (NodeKind::File | NodeKind::Shortcut { .. }, _) => self.skip(),
        }
        Ok(())
    }

    fn skip(&mut self) {
        self.plan.skipped = self.plan.skipped.saturating_add(1);
    }
}

/// The file's current version at `path`; `None` when it has none.
async fn planned(
    tx: &mut dyn Tx,
    node: &Node,
    path: SitePath,
) -> Result<Option<PlannedFile>, AppError> {
    let Some(version) = node.current_version else {
        return Ok(None);
    };
    let Some(version) = tx.version_history().get(node.tenant, version).await? else {
        return Ok(None);
    };
    let mime_type = served_mime_type(&version.mime_type, &path);
    Ok(Some(PlannedFile {
        path,
        node: node.id,
        version: version.id,
        blob: version.blob,
        size: version.size,
        mime_type,
    }))
}

/// Longest MIME type a snapshot file records (`site_snapshot_files.mime_type`, 0904).
pub const MAX_MIME_TYPE_BYTES: usize = 255;

/// The version's MIME type, or a type guessed from the extension when the upload named none
/// (`application/octet-stream`), so a site's pages and assets are served as what they are.
/// Uploads store their `Content-Type` as sent; one longer than [`MAX_MIME_TYPE_BYTES`] is
/// treated as unnamed, so a single odd upload cannot keep the folder from being published.
pub fn served_mime_type(stored: &str, path: &SitePath) -> String {
    const GENERIC: &str = "application/octet-stream";
    let named = !stored.is_empty() && stored.len() <= MAX_MIME_TYPE_BYTES;
    if named && stored != GENERIC {
        return stored.to_owned();
    }
    let extension = path
        .as_str()
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase());
    extension
        .and_then(|ext| guess(&ext))
        .unwrap_or(GENERIC)
        .to_owned()
}

fn guess(extension: &str) -> Option<&'static str> {
    const TYPES: [(&str, &str); 20] = [
        ("html", "text/html"),
        ("htm", "text/html"),
        ("css", "text/css"),
        ("js", "text/javascript"),
        ("mjs", "text/javascript"),
        ("json", "application/json"),
        ("map", "application/json"),
        ("txt", "text/plain"),
        ("xml", "application/xml"),
        ("svg", "image/svg+xml"),
        ("png", "image/png"),
        ("jpg", "image/jpeg"),
        ("jpeg", "image/jpeg"),
        ("gif", "image/gif"),
        ("webp", "image/webp"),
        ("ico", "image/vnd.microsoft.icon"),
        ("wasm", "application/wasm"),
        ("woff2", "font/woff2"),
        ("woff", "font/woff"),
        ("pdf", "application/pdf"),
    ];
    TYPES
        .iter()
        .find(|(ext, _)| *ext == extension)
        .map(|(_, mime)| *mime)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(p: &str) -> SitePath {
        SitePath::from_request(p).unwrap()
    }

    #[test]
    fn generic_types_are_guessed_from_the_extension() {
        let octet = "application/octet-stream";
        assert_eq!(served_mime_type(octet, &path("/index.HTML")), "text/html");
        assert_eq!(served_mime_type("", &path("/a/app.js")), "text/javascript");
        assert_eq!(served_mime_type(octet, &path("/data.bin")), octet);
        assert_eq!(served_mime_type(octet, &path("/README")), octet);
        assert_eq!(
            served_mime_type("text/markdown", &path("/a.html")),
            "text/markdown"
        );
    }

    #[test]
    fn overlong_stored_types_fall_back_to_the_guess() {
        let long = format!("text/x-{}", "a".repeat(MAX_MIME_TYPE_BYTES));
        assert_eq!(served_mime_type(&long, &path("/index.html")), "text/html");
        let generic = "application/octet-stream";
        assert_eq!(served_mime_type(&long, &path("/blob")), generic);
        let longest = format!("text/{}", "a".repeat(MAX_MIME_TYPE_BYTES - 5));
        assert_eq!(served_mime_type(&longest, &path("/a.html")), longest);
    }

    #[test]
    fn limits_bind_only_the_ipfs_and_arweave_targets() {
        let open = SnapshotLimits::for_target(SiteTarget::Rustdrive, 1, 1);
        assert!(open.check(10, 10).is_ok());
        let bounded = SnapshotLimits::for_target(SiteTarget::Ipfs, 2, 100);
        assert!(bounded.check(2, 100).is_ok());
        let err = bounded.check(3, 0).unwrap_err();
        assert_eq!(err.code(), ErrorCode::PayloadTooLarge);
        assert!(err.detail().contains("sites.max_files"));
        let err = SnapshotLimits::for_target(SiteTarget::Arweave, 2, 100)
            .check(1, 101)
            .unwrap_err();
        assert!(err.detail().contains("sites.max_total_bytes"));
    }
}
