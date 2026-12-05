//! Namespaced metadata documents: get, list, put, merge patch and delete (W2-METADATA, tasks
//! 1.2 to 1.5; design D-3.2, decisions C3 to C5).
//!
//! - Reading needs `read` on the node, writing and deleting `write`; an unreadable node is 404,
//!   a readable one without `write` 403 (A15). Quarantined nodes are 404 (C15): their documents
//!   are read through `TreeRepo`, which hides them.
//! - Callers pass a [`MetadataWriter`](rustdrive_domain::MetadataWriter); the namespace write
//!   rule is the domain's (`hook.*` only by its hook, `system.*` only by Rustdrive): a
//!   namespace the writer does not own is 403 after the access check.
//! - `system.labels` is virtual (C4): reading it is 404, writing it 403.
//! - Every write bumps the document's `revision`, from which interfaces derive the `ETag` (C5).
//!   A new document starts at a revision drawn from a fresh ID, so a document deleted and
//!   written again never repeats a revision (an `ETag`) of the deleted one.
//!   The caller's precondition (`If-Match`) sees the current document under its row lock,
//!   before anything changes.
//! - A namespace with a registered schema validates the whole new document against the latest
//!   schema version, so a merge patch is checked as merged, never as the patch alone; the
//!   document records the version it passed (422 `schema_violation` otherwise).
//! - Every write and delete appends `metadata.updated` naming the node, the namespace and the
//!   changed top-level keys, never their values, in the same transaction.
//!
//! Metadata belongs to the node: versions, restores, renames and moves leave it alone, and a
//! copy duplicates it (`tree::copy_node` calls [`MetadataRepo::copy_node`]).
//!
//! [`MetadataRepo::copy_node`]: crate::ports::MetadataRepo::copy_node

mod read;
mod write;

#[cfg(test)]
mod tests;

pub use read::{get_metadata, list_metadata};
pub use write::{Change, DeleteMetadata, WriteMetadata, delete_metadata, write_metadata};

use rustdrive_domain::metadata::MAX_DOC_BYTES;
use rustdrive_domain::{EventKind, MetadataDoc, Namespace, NewEvent, Node, NodeId, TenantId};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::uow::Tx;

/// The `metadata` config section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetadataSettings {
    /// Largest document, in serialized bytes (413 above it).
    pub max_doc_bytes: usize,
}

impl Default for MetadataSettings {
    fn default() -> Self {
        Self {
            max_doc_bytes: MAX_DOC_BYTES,
        }
    }
}

/// The namespace named by a request: 400 `invalid_request` unless it is two lowercase segments.
fn parse_namespace(namespace: &str) -> Result<Namespace, AppError> {
    Ok(Namespace::parse(namespace)?)
}

/// The node as the transaction sees it; `not_found` when it is gone or quarantined.
async fn load_node(tx: &mut dyn Tx, tenant: TenantId, id: NodeId) -> Result<Node, AppError> {
    tx.tree()
        .get(tenant, id)
        .await?
        .ok_or_else(AppError::not_found)
}

/// `metadata.updated` for `namespace` on `node`: the changed top-level keys between `old` and
/// `new`, never their values (spec "Metadata changes are evented").
fn updated_event(
    ctx: &RequestContext,
    node: &Node,
    namespace: &Namespace,
    old: Option<&MetadataDoc>,
    new: Option<&MetadataDoc>,
) -> NewEvent {
    NewEvent::new(
        ctx.tenant,
        EventKind::MetadataUpdated,
        Some(ctx.subject.clone()),
    )
    .node(node)
    .field("namespace", namespace.as_str())
    .field("keys", MetadataDoc::changed_keys(old, new))
}
