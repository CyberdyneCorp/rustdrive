//! Listings and the tree writes: PROPFIND's children, MKCOL, DELETE, MOVE and COPY.

use dav_server::davpath::DavPath;
use dav_server::fs::{DavDirEntry, FsStream};
use futures::stream;
use rustdrive_application::credentials::Principal;
use rustdrive_application::ports::PageRequest;
use rustdrive_application::ports::tree_repo::ChildQuery;
use rustdrive_application::usecases::object_paths;
use rustdrive_application::usecases::tree::{
    self, CopyNode, CreateFolder, ListChildren, UpdateNode,
};
use rustdrive_application::{AppError, Services};
use rustdrive_domain::{Access, Node, NodeKind, Protocol};

use super::locate::{Location, locate, new_child, node_at};
use super::meta::{Entry, NodeMeta};

/// The members of the collection at `path`: the readable buckets at `/`, else the folder's
/// live, readable children. Shortcuts are left out: WebDAV has no links.
pub(crate) async fn read_dir(
    s: &Services,
    principal: &Principal,
    path: &DavPath,
) -> Result<FsStream<Box<dyn DavDirEntry>>, AppError> {
    let entries = match locate(s, principal, path).await? {
        Location::Buckets => buckets(s, principal).await?,
        Location::Node(node) => {
            object_paths::authorize(s, principal, &node, Access::Read, "dav.propfind").await?;
            children(s, principal, &node).await?
        }
        Location::NoBucket | Location::Missing { .. } => return Err(AppError::not_found()),
    };
    let entries = entries.into_iter().map(|entry| {
        let entry: Box<dyn DavDirEntry> = Box::new(entry);
        Ok(entry)
    });
    Ok(Box::pin(stream::iter(entries)))
}

async fn buckets(s: &Services, principal: &Principal) -> Result<Vec<Entry>, AppError> {
    let buckets = object_paths::list_buckets(s, principal, Protocol::Dav).await?;
    Ok(buckets
        .into_iter()
        .map(|bucket| Entry {
            name: bucket.name.as_str().to_owned(),
            meta: NodeMeta::of(&bucket.root),
        })
        .collect())
}

/// Every page of the folder's children (`list_children` keeps only readable ones).
async fn children(
    s: &Services,
    principal: &Principal,
    folder: &Node,
) -> Result<Vec<Entry>, AppError> {
    if folder.kind != NodeKind::Folder {
        return Err(AppError::not_found());
    }
    let mut entries = Vec::new();
    let mut page = PageRequest::first(PageRequest::MAX_LIMIT);
    loop {
        let cmd = ListChildren {
            parent: folder.id,
            query: ChildQuery::default(),
            page: page.clone(),
        };
        let listed = tree::list_children(s, &principal.ctx, cmd).await?;
        entries.extend(
            listed
                .items
                .iter()
                .filter(|view| !matches!(view.node.kind, NodeKind::Shortcut { .. }))
                .map(|view| Entry {
                    name: view.node.name.as_str().to_owned(),
                    meta: NodeMeta::of(&view.node),
                }),
        );
        match listed.next {
            Some(next) => page = PageRequest::after(next, page.limit),
            None => return Ok(entries),
        }
    }
}

/// MKCOL: a new folder.
pub(crate) async fn create_dir(
    s: &Services,
    principal: &Principal,
    path: &DavPath,
) -> Result<(), AppError> {
    let (parent, name) = new_child(s, principal, path, "dav.mkcol").await?;
    let cmd = CreateFolder {
        parent: parent.id,
        name: name.as_str().to_owned(),
    };
    tree::create_folder(s, &principal.ctx, cmd).await?;
    Ok(())
}

/// DELETE: to the trash, with the folder's subtree.
pub(crate) async fn remove(
    s: &Services,
    principal: &Principal,
    path: &DavPath,
) -> Result<(), AppError> {
    let node = node_at(s, principal, path, Access::Write, "dav.delete").await?;
    keep_scope_root(principal, &node)?;
    tree::trash_node(s, &principal.ctx, node.id).await?;
    Ok(())
}

/// A folder-scoped credential's folder is its `/dav/`: it cannot trash or move it away.
fn keep_scope_root(principal: &Principal, node: &Node) -> Result<(), AppError> {
    if principal.scope.root == Some(node.id) {
        return Err(AppError::forbidden(
            "this credential's folder is its root; it cannot be moved or deleted through it",
        ));
    }
    Ok(())
}

/// MOVE: renames and reparents in one update, so the node keeps its ID, subtree and versions.
/// dav-server has already trashed an overwritten destination.
pub(crate) async fn rename(
    s: &Services,
    principal: &Principal,
    from: &DavPath,
    to: &DavPath,
) -> Result<(), AppError> {
    let node = node_at(s, principal, from, Access::Write, "dav.move").await?;
    keep_scope_root(principal, &node)?;
    let (parent, name) = new_child(s, principal, to, "dav.move").await?;
    let mut cmd = UpdateNode::new(node.id);
    if name != node.name {
        cmd.name = Some(name.as_str().to_owned());
    }
    if Some(parent.id) != node.parent {
        cmd.parent = Some(parent.id);
    }
    tree::update_node(s, &principal.ctx, cmd, |_| Ok(())).await?;
    Ok(())
}

/// COPY of a file (dav-server copies a folder member by member): the copy shares the source's
/// blob, so no content is read or written.
pub(crate) async fn copy(
    s: &Services,
    principal: &Principal,
    from: &DavPath,
    to: &DavPath,
) -> Result<(), AppError> {
    let source = node_at(s, principal, from, Access::Read, "dav.copy").await?;
    let (parent, name) = new_child(s, principal, to, "dav.copy").await?;
    let cmd = CopyNode {
        source: source.id,
        parent: Some(parent.id),
        name: Some(name.as_str().to_owned()),
    };
    tree::copy_node(s, &principal.ctx, cmd).await?;
    Ok(())
}
