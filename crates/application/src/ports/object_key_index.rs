//! Key-order listing below a bucket root, for S3 `ListObjectsV2`. Reached through
//! [`crate::uow::Tx::object_keys`] (design D-4a.2, decision C7 of D-4a.6).
//!
//! A key is the `/`-separated path of a node below the bucket root. Files are objects; a folder
//! is never an object, but with a delimiter each folder in the listed level is a common prefix
//! (`name/`, even when empty, so clients see empty folders). Without a delimiter the subtree is
//! walked depth-first with each folder sorted as `name/`, which is exactly lexicographic key
//! order. Only live nodes are listed: trashed and quarantined ones never. Readability is the
//! use case's check (`AuthzPort::readable_nodes` per page).
//!
//! The fake is the reference evaluator: an adapter returns exactly what it returns.

use async_trait::async_trait;
use rustdrive_domain::{Node, NodeId, TenantId};

use crate::error::AppError;

/// One page request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyQuery {
    /// The bucket root folder; keys are relative to it.
    pub root: NodeId,
    /// Only keys starting with this (S3 `prefix`; may end mid-name).
    pub prefix: String,
    /// `delimiter=/`: group everything below the next `/` after `prefix` into common prefixes.
    /// S3 allows other delimiters; the use case refuses them.
    pub delimiter: bool,
    /// Only keys after this one in byte order (the continuation token's or `start-after`).
    pub after: Option<String>,
    /// At most this many entries, objects and common prefixes together.
    pub limit: u16,
}

/// A listed key.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(
    clippy::large_enum_variant,
    reason = "a page is mostly objects; boxing would allocate once per listed object"
)]
pub enum KeyEntry {
    /// A file at `key`.
    Object { key: String, node: Node },
    /// Everything below `prefix` (it ends with `/`), with a delimiter.
    CommonPrefix(String),
}

impl KeyEntry {
    pub fn key(&self) -> &str {
        match self {
            KeyEntry::Object { key, .. } | KeyEntry::CommonPrefix(key) => key,
        }
    }
}

#[async_trait]
pub trait ObjectKeyIndex: Send {
    /// The entries matching `query`, in byte order of their keys.
    async fn list(&mut self, tenant: TenantId, query: &KeyQuery)
    -> Result<Vec<KeyEntry>, AppError>;
}
