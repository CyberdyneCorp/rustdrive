//! Copy a file, shortcut or folder subtree. Content is shared by reference: each copied
//! version points at the source's blob and adds one to its reference count, so no bytes are
//! read or written in blob storage.
//!
//! Metadata documents and labels belong to the node, so each copied node gets its source's
//! (decision C5); stars, grants, links, annotations and comments stay with the source.
//!
//! Confidential folders are no exception: their flag governs new uploads only, so a copy into
//! or out of one shares the source's blob and is not re-encrypted. A copied folder keeps the
//! source's flag; the flag only tightens how later uploads are stored and grants no access, so
//! carrying it over needs no manage access.

use std::collections::HashMap;

use rustdrive_domain::{
    Access, DomainError, NewNode, Node, NodeId, NodeName, Placement, Scope, Version, VersionId,
};

use super::create::created_event;
use super::{Listing, NodeView, ensure_name_free, free_name, list_all, lock_node, reload, view};
use crate::content::{Charge, reference_version};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::outbox::tuples::enqueue_parents;
use crate::outbox::undo::RemoveCreated;
use crate::ports::OutboxId;
use crate::quota::{self, Meter};
use crate::uow::Tx;
use crate::usecases::{Services, access, locks};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyNode {
    pub source: NodeId,
    /// The folder the copy goes into; the source's parent by default.
    pub parent: Option<NodeId>,
    /// The copy's name. By default the source's name, suffixed ` (n)` when it is taken; an
    /// explicit name that is taken is a `name_conflict`.
    pub name: Option<String>,
}

/// Copies `source` (with its live subtree for a folder) and records one `file.created` for the
/// copy, with `copy_of` naming the source. Each copied version counts against the copier.
///
/// Needs read access to the source and write access to the target folder. Fails with
/// `depth_limit` when the copied subtree would end up past the nesting limit, `invalid_request`
/// across drives, `conflict` for a trashed source, `quota_exceeded` when the copied versions do
/// not fit the tenant's limit or the copier's cap (nothing is copied).
pub async fn copy_node(
    s: &Services,
    ctx: &RequestContext,
    cmd: CopyNode,
) -> Result<NodeView, AppError> {
    ctx.require_scope(Scope::Write)?;
    let name = cmd.name.map(NodeName::parse).transpose()?;
    access::authorize_node(s, ctx, cmd.source, Access::Read).await?;
    let target = match cmd.parent {
        Some(parent) => parent,
        None => source_parent(s, ctx, cmd.source).await?,
    };
    access::authorize_node(s, ctx, target, Access::Write).await?;

    let mut tx = s.uow.begin().await?;
    let copier = Copier { s, ctx };
    let (created, pending) = copier.run(tx.as_mut(), cmd.source, target, name).await?;
    let result = view(tx.as_mut(), ctx, created[0].clone()).await?;
    let undo = RemoveCreated::new(ctx, created, None);
    tx.commit().await?;
    s.relationships.deliver(ctx.tenant, &pending, &undo).await?;
    Ok(result)
}

/// The source's parent, for a copy next to it. A drive root has none: name a parent.
async fn source_parent(
    s: &Services,
    ctx: &RequestContext,
    source: NodeId,
) -> Result<NodeId, AppError> {
    let mut tx = s.uow.begin().await?;
    let node = reload(tx.as_mut(), ctx.tenant, source).await?;
    node.parent
        .ok_or_else(|| AppError::invalid("a drive root has no parent; name the target folder"))
}

/// The bytes a copy of `source` with `subtree` adds: the current versions of its live files.
fn copied_bytes(source: &Node, subtree: &[Node]) -> u64 {
    std::iter::once(source)
        .chain(subtree.iter().filter(|n| !n.is_trashed()))
        .filter(|n| n.current_version.is_some())
        .map(|n| n.size)
        .fold(0u64, u64::saturating_add)
}

struct Copier<'a> {
    s: &'a Services,
    ctx: &'a RequestContext,
}

impl Copier<'_> {
    async fn run(
        &self,
        tx: &mut dyn Tx,
        source: NodeId,
        target: NodeId,
        name: Option<NodeName>,
    ) -> Result<(Vec<Node>, Vec<OutboxId>), AppError> {
        let tenant = self.ctx.tenant;
        let source = reload(tx, tenant, source).await?;
        if source.is_trashed() {
            return Err(DomainError::TrashState.into());
        }
        let target = lock_node(tx, tenant, target).await?;
        locks::ensure_writable(tx, self.ctx, target.id, self.s.clock.now()).await?;
        self.check_placement(tx, &source, &target).await?;
        let name = match name {
            Some(name) => {
                ensure_name_free(tx, tenant, target.id, &name, None).await?;
                name
            }
            None => free_name(tx, tenant, target.id, &source.name, source.kind).await?,
        };
        // Read the whole subtree before writing, so a folder copied into itself does not copy
        // its own copy.
        let subtree = if source.is_folder() {
            list_all(tx, tenant, Listing::Subtree(source.id)).await?
        } else {
            Vec::new()
        };
        // The fast check by the copied files' total (Q11); each copied version is charged.
        let total = copied_bytes(&source, &subtree);
        quota::precheck(tx, tenant, &self.ctx.subject, total).await?;
        let copy = self.copy_one(tx, &source, &target, name.clone()).await?;
        let mut copies = vec![copy.clone()];
        copies.extend(self.copy_subtree(tx, &source, &copy, subtree).await?);
        let event = created_event(self.ctx, &copy, &target).field("copy_of", source.id.to_string());
        tx.events().append(&event).await?;
        let pending = enqueue_parents(tx, &copies).await?;
        Ok((copies, pending))
    }

    /// Same drive, a live folder as target, and the nesting limit for the source's subtree.
    async fn check_placement(
        &self,
        tx: &mut dyn Tx,
        source: &Node,
        target: &Node,
    ) -> Result<(), AppError> {
        let ancestors = tx.tree().ancestors(target.tenant, target.id).await?;
        let subtree_height = tx.tree().subtree_height(source.tenant, source.id).await?;
        Placement {
            node: source,
            target,
            target_ancestors: &ancestors,
            subtree_height,
        }
        .check_copy(self.s.settings.max_depth)?;
        Ok(())
    }

    /// Copies the live nodes of `subtree` (parents before children) under `copy`; returns the
    /// copies.
    async fn copy_subtree(
        &self,
        tx: &mut dyn Tx,
        source: &Node,
        copy: &Node,
        subtree: Vec<Node>,
    ) -> Result<Vec<Node>, AppError> {
        let mut copies: HashMap<NodeId, Node> = HashMap::from([(source.id, copy.clone())]);
        let mut created = Vec::new();
        for node in subtree.into_iter().filter(|n| !n.is_trashed()) {
            // A trashed folder's descendants are trashed too, so every live node's parent was
            // copied before it.
            let Some(parent) = node.parent.and_then(|p| copies.get(&p)).cloned() else {
                continue;
            };
            let child = self.copy_one(tx, &node, &parent, node.name.clone()).await?;
            created.push(child.clone());
            copies.insert(node.id, child);
        }
        Ok(created)
    }

    /// One node copied under `parent` as `name`, sharing the current version's blob, with the
    /// source's metadata documents and labels.
    async fn copy_one(
        &self,
        tx: &mut dyn Tx,
        source: &Node,
        parent: &Node,
        name: NodeName,
    ) -> Result<Node, AppError> {
        let now = self.s.clock.now();
        let new = NewNode {
            id: NodeId::from_uuid(self.s.ids.next()),
            kind: source.kind,
            name,
            created_by: self.ctx.subject.clone(),
            at: now,
        };
        let mut node = Node::child_of(parent, new, self.s.settings.max_depth)?;
        node.mime_type.clone_from(&source.mime_type);
        node.size = source.size;
        node.description.clone_from(&source.description);
        node.confidential = source.confidential;
        let version = match source.current_version {
            Some(id) => Some(self.version_copy(tx, id, &node).await?),
            None => None,
        };
        node.current_version = version.as_ref().map(|v| v.id);
        tx.tree().insert(&node).await?;
        if let Some(version) = version {
            tx.versions().insert(&version).await?;
            let meter = Meter::new(&self.s.settings.quotas.levels, Some(&self.ctx.subject), now);
            reference_version(tx, meter, &version, Charge::Checked).await?;
        }
        let by = &self.ctx.subject;
        tx.metadata()
            .copy_node(node.tenant, source.id, node.id, by, now)
            .await?;
        tx.labels()
            .copy_node(node.tenant, source.id, node.id, by, now)
            .await?;
        Ok(node)
    }

    /// Version 1 of the copy `node`, referencing the blob of the source's version `id`.
    async fn version_copy(
        &self,
        tx: &mut dyn Tx,
        id: VersionId,
        node: &Node,
    ) -> Result<Version, AppError> {
        let source = tx
            .version_history()
            .get(node.tenant, id)
            .await?
            .ok_or_else(|| AppError::internal("a file's current version is missing"))?;
        Ok(Version {
            id: VersionId::from_uuid(self.s.ids.next()),
            node: node.id,
            number: 1,
            label: None,
            keep_forever: false,
            created_by: self.ctx.subject.clone(),
            created_at: node.created_at,
            ..source
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustdrive_domain::{DepthLimit, EventKind, NodeKind};

    use super::super::testing::{file, folder, refcount, stored};
    use super::super::trash_node;
    use crate::error::ErrorCode;
    use crate::fakes::{BlobCalls, FakeWorld};

    const TWO_GIB: u64 = 2 * 1024 * 1024 * 1024;

    async fn copy(world: &FakeWorld, cmd: CopyNode) -> Result<NodeView, AppError> {
        copy_node(&world.services, &world.ctx("alice"), cmd).await
    }

    fn into(source: NodeId, parent: NodeId) -> CopyNode {
        CopyNode {
            source,
            parent: Some(parent),
            name: None,
        }
    }

    #[tokio::test]
    async fn copying_a_2_gib_file_shares_its_top_blobnd_writes_no_bytes() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let dest = folder(&world, "alice", root.id, "dest").await;
        let (big, blob) = file(&world, &root, "big.iso", TWO_GIB).await;

        let copied = copy(&world, into(big.id, dest.id)).await.unwrap().node;

        assert_eq!(
            world.blobs.calls(),
            BlobCalls::default(),
            "no blob store call"
        );
        assert_eq!(refcount(&world, blob).await, 2);
        assert_eq!((copied.size, copied.name.as_str()), (TWO_GIB, "big.iso"));
        let state = world.uow.state().await;
        let version = &state.versions.versions[&copied.current_version.unwrap()];
        assert_eq!(
            (version.blob, version.number, version.node),
            (blob, 1, copied.id)
        );
        let events = world.uow.events_of(EventKind::FileCreated).await;
        assert_eq!(
            events.last().unwrap().payload["copy_of"],
            big.id.to_string()
        );
    }

    #[tokio::test]
    async fn a_confidential_folder_copies_by_reference_and_keeps_its_flag() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let secret = folder(&world, "alice", root.id, "secret").await;
        world
            .uow
            .shared_state()
            .lock()
            .await
            .tree
            .nodes
            .get_mut(&secret.id)
            .unwrap()
            .confidential = true;
        let (_, blob) = file(&world, &secret, "plan.pdf", 4).await;

        let copied = copy(&world, into(secret.id, root.id)).await.unwrap().node;

        assert!(copied.confidential);
        assert_eq!(world.blobs.calls(), BlobCalls::default());
        assert_eq!(refcount(&world, blob).await, 2, "shared, not re-encrypted");
    }

    #[tokio::test]
    async fn a_copy_next_to_its_source_gets_a_suffix_and_an_explicit_taken_name_conflicts() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let (report, _) = file(&world, &root, "Report.pdf", 10).await;
        let next_to = CopyNode {
            source: report.id,
            parent: None,
            name: None,
        };

        let first = copy(&world, next_to.clone()).await.unwrap().node;
        let second = copy(&world, next_to).await.unwrap().node;
        assert_eq!(first.name.as_str(), "Report (1).pdf");
        assert_eq!(second.name.as_str(), "Report (2).pdf");

        let named = CopyNode {
            name: Some("Report.pdf".into()),
            ..into(report.id, root.id)
        };
        let err = copy(&world, named).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::NameConflict);
    }

    #[tokio::test]
    async fn copying_a_folder_copies_its_live_subtree_and_adds_one_ref_per_file() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let src = folder(&world, "alice", root.id, "src").await;
        let inner = folder(&world, "alice", src.id, "inner").await;
        let (_, top_blob) = file(&world, &src, "a.pdf", 5).await;
        let (_, nested_blob) = file(&world, &inner, "b.pdf", 6).await;
        let gone = folder(&world, "alice", src.id, "gone").await;
        file(&world, &gone, "c.pdf", 7).await;
        trash_node(&world.services, &world.ctx("alice"), gone.id)
            .await
            .unwrap();
        let before = world.uow.state().await.events.events.len();

        let copied = copy(&world, into(src.id, src.id)).await.unwrap().node;

        let state = world.uow.state().await;
        let descendants: Vec<&Node> = state
            .tree
            .nodes
            .values()
            .filter(|n| n.id > copied.id)
            .collect();
        let mut names: Vec<&str> = descendants.iter().map(|n| n.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            ["a.pdf", "b.pdf", "inner"],
            "trashed nodes are not copied"
        );
        assert_eq!(copied.parent, Some(src.id), "a folder copied into itself");
        assert_eq!(refcount(&world, top_blob).await, 2);
        assert_eq!(refcount(&world, nested_blob).await, 2);
        assert_eq!(
            state.events.events.len(),
            before + 1,
            "one event for the copy"
        );
        assert_eq!(world.blobs.calls(), BlobCalls::default());
    }

    /// Decision C5: documents and labels follow every copied node; stars stay behind.
    #[tokio::test]
    async fn a_copy_carries_its_sources_metadata_and_labels_but_not_stars() {
        use rustdrive_domain::{
            Label, LabelColor, LabelId, LabelName, MetadataDoc, MetadataEntry, Namespace, SubjectId,
        };
        use serde_json::json;

        let world = FakeWorld::new();
        let t = world.tenant();
        let (_, root) = world.personal_drive("alice").await;
        let src = folder(&world, "alice", root.id, "src").await;
        let (inner, _) = file(&world, &src, "a.pdf", 5).await;
        let label = LabelId::from_uuid(uuid::Uuid::from_u128(7));
        let namespace = Namespace::parse("legal.contract").unwrap();
        {
            let state = world.uow.shared_state();
            let mut state = state.lock().await;
            state.labels.labels.insert(
                (t, label),
                Label {
                    id: label,
                    tenant: t,
                    name: LabelName::parse("finance").unwrap(),
                    color: LabelColor::parse("#2e7d32").unwrap(),
                    created_by: SubjectId::new("alice"),
                    created_at: root.created_at,
                },
            );
            state.labels.on_nodes.insert((t, src.id, label));
            state.labels.on_nodes.insert((t, inner.id, label));
            let entry = MetadataEntry {
                tenant: t,
                node: inner.id,
                namespace: namespace.clone(),
                doc: MetadataDoc::parse(json!({"status": "signed"}), 65_536).unwrap(),
                schema_version: Some(1),
                revision: 4,
                updated_by: SubjectId::new("bob"),
                updated_at: root.created_at,
            };
            state
                .metadata
                .docs
                .insert((t, inner.id, namespace.clone()), entry);
            let star = (t, SubjectId::new("alice"), inner.id);
            state.stars.stars.insert(star, 1);
        }

        let copied = copy(&world, into(src.id, root.id)).await.unwrap().node;

        let state = world.uow.state().await;
        let copied_inner = state
            .tree
            .nodes
            .values()
            .find(|n| n.parent == Some(copied.id))
            .unwrap();
        assert!(state.labels.on_nodes.contains(&(t, copied.id, label)));
        assert!(state.labels.on_nodes.contains(&(t, copied_inner.id, label)));
        let doc = &state.metadata.docs[&(t, copied_inner.id, namespace)];
        assert_eq!(doc.doc.as_map()["status"], "signed");
        assert_eq!((doc.revision, doc.schema_version), (1, Some(1)));
        assert_eq!(
            doc.updated_by.as_str(),
            "alice",
            "the copier wrote the copy"
        );
        let star = (t, SubjectId::new("alice"), copied_inner.id);
        assert!(!state.stars.stars.contains_key(&star));
    }

    #[tokio::test]
    async fn copying_a_shortcut_keeps_its_target() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let target = folder(&world, "alice", root.id, "t").await;
        let shortcut = super::super::create_node(
            &world.services,
            &world.ctx("alice"),
            super::super::CreateNode {
                parent: root.id,
                name: "link".into(),
                kind: super::super::NewKind::Shortcut { target: target.id },
                description: None,
            },
        )
        .await
        .unwrap();

        let copied = copy(&world, into(shortcut.id, target.id))
            .await
            .unwrap()
            .node;

        assert_eq!(copied.kind, NodeKind::Shortcut { target: target.id });
    }

    #[tokio::test]
    async fn the_copy_counts_the_subtree_height_against_the_limit() {
        let mut world = FakeWorld::new();
        world.services.settings.max_depth = DepthLimit::new(3);
        let (_, root) = world.personal_drive("alice").await;
        let src = folder(&world, "alice", root.id, "src").await;
        folder(&world, "alice", src.id, "inner").await;
        let d1 = folder(&world, "alice", root.id, "d1").await;
        let d2 = folder(&world, "alice", d1.id, "d2").await;

        let err = copy(&world, into(src.id, d2.id)).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::DepthLimit);
        copy(&world, into(src.id, d1.id)).await.unwrap();
    }

    #[tokio::test]
    async fn copies_need_read_on_the_source_and_write_on_the_target() {
        let world = FakeWorld::new();
        let (_, alices) = world.personal_drive("alice").await;
        let (_, bobs) = world.personal_drive("bob").await;
        let a = folder(&world, "alice", alices.id, "a").await;

        let err = copy_node(&world.services, &world.ctx("bob"), into(a.id, bobs.id))
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);
        let err = copy(&world, into(a.id, bobs.id)).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);
    }

    #[tokio::test]
    async fn trashed_sources_and_cross_drive_targets_are_refused() {
        let world = FakeWorld::new();
        let (_, root) = world.personal_drive("alice").await;
        let (_, team) = world.shared_drive("Team", "alice").await;
        let a = folder(&world, "alice", root.id, "a").await;

        let err = copy(&world, into(a.id, team.id)).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest);

        trash_node(&world.services, &world.ctx("alice"), a.id)
            .await
            .unwrap();
        let err = copy(&world, into(a.id, root.id)).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Conflict);
        assert!(stored(&world, a.id).await.unwrap().is_trashed());
    }
}
