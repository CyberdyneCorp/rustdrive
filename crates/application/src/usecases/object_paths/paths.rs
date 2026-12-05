//! A `/`-separated path below a root folder to a node (S3 keys, WebDAV paths).

use rustdrive_domain::{Node, NodeKind, NodeName};

use crate::error::AppError;
use crate::usecases::Services;

/// Where a path leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    /// The live node at the path (the root itself for an empty path).
    Found(Node),
    /// Nothing is there yet: `parent` is the deepest existing folder on the path and `missing`
    /// the names below it, at least one. A writer creates them (S3 `PutObject` creates missing
    /// folders); a reader answers 404.
    Missing {
        parent: Node,
        missing: Vec<NodeName>,
    },
}

impl Resolved {
    /// The node, or 404 `not_found` when nothing is at the path.
    pub fn into_node(self) -> Result<Node, AppError> {
        match self {
            Resolved::Found(node) => Ok(node),
            Resolved::Missing { .. } => Err(AppError::not_found()),
        }
    }
}

/// The names of `path`, root first. Leading and trailing slashes are ignored (an S3 folder
/// marker `a/b/` names `a/b`); an empty segment inside the path (`a//b`) or a segment that is
/// not a valid node name (`..`) is 400 `invalid_request`.
pub fn split_path(path: &str) -> Result<Vec<NodeName>, AppError> {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    trimmed
        .split('/')
        .map(|segment| {
            if segment.is_empty() {
                return Err(AppError::invalid("a path has no empty segments"));
            }
            Ok(NodeName::parse(segment)?)
        })
        .collect()
}

/// Walks `path` down from `root` through live children (`find_child`, which hides trashed and
/// quarantined nodes). Checks no access: the caller authorizes the node it acts on with
/// [`super::authorize`]. Descending into a file is 404 `not_found`.
pub async fn resolve_path(s: &Services, root: &Node, path: &str) -> Result<Resolved, AppError> {
    let names = split_path(path)?;
    let mut tx = s.uow.begin().await?;
    let mut current = root.clone();
    for (depth, name) in names.iter().enumerate() {
        if current.kind != NodeKind::Folder {
            return Err(AppError::not_found());
        }
        let child = tx
            .tree()
            .find_child(current.tenant, current.id, name)
            .await?;
        match child {
            Some(child) => current = child,
            None => {
                return Ok(Resolved::Missing {
                    parent: current,
                    missing: names[depth..].to_vec(),
                });
            }
        }
    }
    Ok(Resolved::Found(current))
}
