//! The label catalog and the labels on nodes (`labels`, `node_labels`). Reached through
//! [`crate::uow::Tx::labels`].
//!
//! Names are unique per tenant compared case-insensitively ([`LabelName::key`]). Labels on a
//! node survive versions, renames and moves, and a copy duplicates them (decision C5). Every
//! attach, detach and deletion is reported by the use case as `metadata.updated` with
//! namespace `system.labels` (decision C6).

use std::collections::BTreeMap;

use async_trait::async_trait;
use rustdrive_domain::{
    DriveId, Label, LabelId, LabelName, NodeId, SubjectId, TenantId, Timestamp,
};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

/// A node a deleted label was detached from, with its drive: enough for the node's
/// `metadata.updated` event, whatever the node's state (quarantined and trashed included).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct DetachedNode {
    pub node: NodeId,
    pub drive: DriveId,
}

#[async_trait]
pub trait LabelRepo: Send {
    /// Adds a label to the catalog; a name taken case-insensitively is 409 `name_conflict`.
    async fn create(&mut self, label: &Label) -> Result<(), AppError>;

    async fn get(&mut self, tenant: TenantId, id: LabelId) -> Result<Option<Label>, AppError>;

    /// Like [`Self::get`], and locks the label until the transaction ends (`SELECT ... FOR
    /// UPDATE`), so a rename records the `old` value it replaced.
    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        id: LabelId,
    ) -> Result<Option<Label>, AppError>;

    /// The label named `name`, compared case-insensitively.
    async fn find_by_name(
        &mut self,
        tenant: TenantId,
        name: &LabelName,
    ) -> Result<Option<Label>, AppError>;

    /// The catalog, by lowercase name.
    async fn list(&mut self, tenant: TenantId, page: &PageRequest)
    -> Result<Page<Label>, AppError>;

    /// The `limit` labels attached to the most nodes, the most used first and by ID among
    /// equals; labels on no node come last (what a model may choose from, AI pipeline AI3).
    async fn most_used(&mut self, tenant: TenantId, limit: u16) -> Result<Vec<Label>, AppError>;

    /// Renames or recolors `label` (matched by tenant and ID); returns whether it existed. A
    /// new name taken by another label is 409 `name_conflict`.
    async fn update(&mut self, label: &Label) -> Result<bool, AppError>;

    /// Deletes the label and detaches it from every node; returns every node it was on,
    /// quarantined ones included, so the use case writes one `metadata.updated` per node in
    /// the same transaction. `None` when the label does not exist.
    async fn delete(
        &mut self,
        tenant: TenantId,
        id: LabelId,
    ) -> Result<Option<Vec<DetachedNode>>, AppError>;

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

    /// Attaches every label of `source` to its fresh copy `copy` (decision C5). A label
    /// deleted concurrently is left out rather than failing the copy.
    async fn copy_node(
        &mut self,
        tenant: TenantId,
        source: NodeId,
        copy: NodeId,
        by: &SubjectId,
        at: Timestamp,
    ) -> Result<(), AppError>;
}
