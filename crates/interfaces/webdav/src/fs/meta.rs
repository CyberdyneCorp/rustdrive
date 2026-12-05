//! What dav-server shows of a node: kind, size, times and `ETag`.

use std::time::SystemTime;

use dav_server::davpath::DavPath;
use dav_server::fs::{DavDirEntry, DavMetaData, FsFuture, FsResult};
use rustdrive_application::credentials::Principal;
use rustdrive_application::{AppError, Services};
use rustdrive_domain::{Access, Node, NodeKind};

use super::locate::{Location, locate};
use rustdrive_application::usecases::object_paths;

/// The metadata of a node, or of the bucket list at `/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NodeMeta {
    dir: bool,
    len: u64,
    modified: SystemTime,
    created: SystemTime,
    etag: Option<String>,
}

impl NodeMeta {
    pub(crate) fn of(node: &Node) -> Self {
        let dir = node.kind == NodeKind::Folder;
        Self {
            dir,
            len: if dir { 0 } else { node.size },
            modified: node.updated_at.into(),
            created: node.created_at.into(),
            etag: Some(etag(node)),
        }
    }

    /// The bucket list: a folder that never changes.
    fn buckets() -> Self {
        Self {
            dir: true,
            len: 0,
            modified: SystemTime::UNIX_EPOCH,
            created: SystemTime::UNIX_EPOCH,
            etag: None,
        }
    }
}

/// A strong tag for the node's state: its current version for a file (a PUT changes it), its
/// revision for a folder. dav-server adds the quotes.
fn etag(node: &Node) -> String {
    match node.current_version {
        Some(version) => format!("{}", version.as_uuid().simple()),
        None => format!("{}-{}", node.id.as_uuid().simple(), node.revision),
    }
}

impl DavMetaData for NodeMeta {
    fn len(&self) -> u64 {
        self.len
    }

    fn modified(&self) -> FsResult<SystemTime> {
        Ok(self.modified)
    }

    fn created(&self) -> FsResult<SystemTime> {
        Ok(self.created)
    }

    fn is_dir(&self) -> bool {
        self.dir
    }

    fn is_symlink(&self) -> bool {
        false
    }

    fn etag(&self) -> Option<String> {
        self.etag.clone()
    }
}

/// One listed child: its name and metadata, read with the listing.
pub(crate) struct Entry {
    pub(crate) name: String,
    pub(crate) meta: NodeMeta,
}

impl DavDirEntry for Entry {
    fn name(&self) -> Vec<u8> {
        self.name.as_bytes().to_vec()
    }

    fn metadata(&self) -> FsFuture<'_, Box<dyn DavMetaData>> {
        let meta: Box<dyn DavMetaData> = Box::new(self.meta.clone());
        Box::pin(std::future::ready(Ok(meta)))
    }
}

/// The metadata at `path`, for a caller who can read it (404 otherwise).
pub(crate) async fn of_path(
    s: &Services,
    principal: &Principal,
    path: &DavPath,
) -> Result<Box<dyn DavMetaData>, AppError> {
    let meta = match locate(s, principal, path).await? {
        Location::Buckets => NodeMeta::buckets(),
        // WebDAV has no links: a shortcut is not shown.
        Location::Node(node) if matches!(node.kind, NodeKind::Shortcut { .. }) => {
            return Err(AppError::not_found());
        }
        Location::Node(node) => {
            object_paths::authorize(s, principal, &node, Access::Read, "dav.propfind").await?;
            NodeMeta::of(&node)
        }
        Location::NoBucket | Location::Missing { .. } => return Err(AppError::not_found()),
    };
    Ok(Box::new(meta))
}
