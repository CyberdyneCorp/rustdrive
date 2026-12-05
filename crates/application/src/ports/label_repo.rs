//! The label catalog and the labels on nodes (`labels`, `node_labels`). Reached through
//! [`crate::uow::Tx::labels`].
//!
//! Names are unique per tenant compared case-insensitively ([`LabelName::key`]). Labels on a
//! node survive versions, renames and moves, and a copy duplicates them (decision C5). Every
//! attach, detach and deletion is reported by the use case as `metadata.updated` with
//! namespace `system.labels` (decision C6).

use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{Label, LabelId, LabelName, NodeId, SubjectId, TenantId, Timestamp};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

#[async_trait]
pub trait LabelRepo: Send {
    /// Adds a label to the catalog; a name taken case-insensitively is 409 `name_conflict`.
    async fn create(&mut self, label: &Label) -> Result<(), AppError>;

    async fn get(&mut self, tenant: TenantId, id: LabelId) -> Result<Option<Label>, AppError>;

    /// The label named `name`, compared case-insensitively.
    async fn find_by_name(
        &mut self,
        tenant: TenantId,
        name: &LabelName,
    ) -> Result<Option<Label>, AppError>;

    /// The catalog, by lowercase name.
    async fn list(&mut self, tenant: TenantId, page: &PageRequest)
    -> Result<Page<Label>, AppError>;

    /// Renames or recolors `label` (matched by tenant and ID); returns whether it existed. A
    /// new name taken by another label is 409 `name_conflict`.
    async fn update(&mut self, label: &Label) -> Result<bool, AppError>;

    /// Deletes the label and detaches it from every node; returns the nodes it was on, so the
    /// use case writes one `metadata.updated` per node in the same transaction. `None` when
    /// the label does not exist.
    async fn delete(
        &mut self,
        tenant: TenantId,
        id: LabelId,
    ) -> Result<Option<Vec<NodeId>>, AppError>;

    /// Attaches the label to the node; returns `false` when it was already attached.
    async fn attach(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        label: LabelId,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<bool, AppError>;

    /// Detaches the label; returns whether it was attached.
    async fn detach(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        label: LabelId,
    ) -> Result<bool, AppError>;

    /// The labels of each of `nodes`, by lowercase name, in one read (the `fields=labels`
    /// expansion of a page, decision C10). Nodes without labels are absent from the map.
    async fn labels_of(
        &mut self,
        tenant: TenantId,
        nodes: &[NodeId],
    ) -> Result<BTreeMap<NodeId, Vec<Label>>, AppError>;

    /// Attaches every label of `source` to its fresh copy `copy` (decision C5).
    async fn copy_node(
        &mut self,
        tenant: TenantId,
        source: NodeId,
        copy: NodeId,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<(), AppError>;
}
