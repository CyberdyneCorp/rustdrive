//! A dav-server path to what it names, afresh on every call.

use dav_server::davpath::DavPath;
use rustdrive_application::credentials::Principal;
use rustdrive_application::usecases::object_paths::{self, Resolved};
use rustdrive_application::{AppError, ErrorCode, Services};
use rustdrive_domain::{Access, DomainError, Node, NodeName, Protocol};

/// What a path names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Location {
    /// `/` of a credential without a folder: the buckets themselves, which only list.
    Buckets,
    /// A bucket name below `/` that is not one (`/dav/new-drive`): nothing can be created there.
    NoBucket,
    /// A live node: a bucket's root folder or a node below it.
    Node(Node),
    /// Nothing yet: `parent` is the deepest existing folder and `missing` the names below it.
    Missing {
        parent: Node,
        missing: Vec<NodeName>,
    },
}

/// Resolves `path` for the principal, checking no access below the bucket (the caller
/// authorizes what it acts on). A folder-scoped credential resolves below its folder; an
/// unknown or unreadable bucket is 404.
pub(crate) async fn locate(
    s: &Services,
    principal: &Principal,
    path: &DavPath,
) -> Result<Location, AppError> {
    let path = std::str::from_utf8(path.as_bytes()).map_err(|_| AppError::not_found())?;
    if let Some(root) = object_paths::scope_root(s, principal).await? {
        return walk(s, &root, path).await;
    }
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        return Ok(Location::Buckets);
    }
    let (bucket, rest) = trimmed.split_once('/').unwrap_or((trimmed, ""));
    match object_paths::resolve_bucket(s, principal, bucket, Protocol::Dav).await {
        Ok(bucket) => walk(s, &bucket.root, rest).await,
        Err(err) if rest.is_empty() && err.code() == ErrorCode::NotFound => Ok(Location::NoBucket),
        Err(err) => Err(err),
    }
}

async fn walk(s: &Services, root: &Node, path: &str) -> Result<Location, AppError> {
    Ok(match object_paths::resolve_path(s, root, path).await? {
        Resolved::Found(node) => Location::Node(node),
        Resolved::Missing { parent, missing } => Location::Missing { parent, missing },
    })
}

/// The live node at `path`, once the principal is allowed `needed` on it (`operation` names
/// it in `authz.denied`). The bucket list and anything missing are 404.
pub(crate) async fn node_at(
    s: &Services,
    principal: &Principal,
    path: &DavPath,
    needed: Access,
    operation: &'static str,
) -> Result<Node, AppError> {
    match locate(s, principal, path).await? {
        Location::Node(node) => {
            object_paths::authorize(s, principal, &node, needed, operation).await?;
            Ok(node)
        }
        _ => Err(AppError::not_found()),
    }
}

/// Where a new node at `path` goes: its parent folder (write access checked) and its name.
/// The bucket level is 403 (WebDAV creates no drives); a path whose parent is missing is 404,
/// which dav-server answers `409 Conflict`; an existing node is `name_conflict` once it is
/// readable (404 otherwise, as everywhere).
pub(crate) async fn new_child(
    s: &Services,
    principal: &Principal,
    path: &DavPath,
    operation: &'static str,
) -> Result<(Node, NodeName), AppError> {
    match locate(s, principal, path).await? {
        Location::Buckets | Location::NoBucket => Err(AppError::forbidden(
            "WebDAV creates nothing beside the drives; create inside one",
        )),
        Location::Node(node) => {
            object_paths::authorize(s, principal, &node, Access::Read, operation).await?;
            Err(DomainError::NameConflict.into())
        }
        Location::Missing {
            parent,
            mut missing,
        } => {
            let name = missing.pop().filter(|_| missing.is_empty());
            let name = name.ok_or_else(AppError::not_found)?;
            object_paths::authorize(s, principal, &parent, Access::Write, operation).await?;
            Ok((parent, name))
        }
    }
}
