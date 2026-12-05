//! Metadata documents (`metadata`, design D-3.2). Reached through [`crate::uow::Tx::metadata`].
//!
//! One row per node and namespace; `system.labels` is never stored (decision C4). The
//! `metadata` use cases check node access and the namespace write rule before they call this
//! port; the port neither knows the caller nor reads `nodes`, so a quarantined node's documents
//! are hidden by the use case's `TreeRepo` read (decision C15).

use async_trait::async_trait;
use rustdrive_domain::{MetadataEntry, Namespace, NodeId, SubjectId, TenantId, Timestamp};

use crate::error::AppError;

#[async_trait]
pub trait MetadataRepo: Send {
    /// The node's document of `namespace`.
    async fn get(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        namespace: &Namespace,
    ) -> Result<Option<MetadataEntry>, AppError>;

    /// Like [`Self::get`], locking the row until the transaction ends (`If-Match` checks and
    /// merge patches read, compare and write under the lock).
    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        namespace: &Namespace,
    ) -> Result<Option<MetadataEntry>, AppError>;

    /// Every stored document of the node, by namespace.
    async fn list(
        &mut self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<Vec<MetadataEntry>, AppError>;

    /// Inserts or replaces the document of `(entry.node, entry.namespace)` as given; the use
    /// case sets the bumped `revision`, the schema version and the writer.
    async fn put(&mut self, entry: &MetadataEntry) -> Result<(), AppError>;

    /// Deletes the document; returns whether it existed.
    async fn delete(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        namespace: &Namespace,
    ) -> Result<bool, AppError>;

    /// Copies every document of `source` to its fresh copy `copy` (decision C5), keeping each
    /// document and schema version; the copies start at revision 1, written by `by` at `at`.
    async fn copy_node(
        &mut self,
        tenant: TenantId,
        source: NodeId,
        copy: NodeId,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<(), AppError>;
}
