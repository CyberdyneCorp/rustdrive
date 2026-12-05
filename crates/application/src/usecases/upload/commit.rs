//! The commit shared by simple and resumable uploads: blob, version, node and event in the
//! caller's transaction, after the pre-commit hook accepted the version.

use rustdrive_domain::{
    Blob, EventKind, NewEvent, NewNode, Node, NodeId, NodeKind, Timestamp, Version, VersionId,
};

use super::target::Placement;
use crate::context::RequestContext;
use crate::error::AppError;
use crate::outbox::tuples::enqueue_parents;
use crate::ports::BlobStore;
use crate::ports::OutboxId;
use crate::ports::hook_runner::{PreCommit, Verdict};
use crate::uow::Tx;
use crate::usecases::{Services, locks};

/// What a commit adds.
pub(super) struct NewContent<'a> {
    pub placement: Placement,
    pub blob: &'a Blob,
    pub mime_type: &'a str,
}

/// Adds a version referencing `content.blob` (one more reference), makes it the current
/// version of a new or existing file, appends the event and asks the pre-commit hook. A WebDAV
/// lock of someone else on the file (or, for a new file, its folder) is 423 `locked`. A new
/// file's `parent` relationship is enqueued; the caller commits and delivers it.
pub(super) async fn record_version(
    s: &Services,
    ctx: &RequestContext,
    tx: &mut dyn Tx,
    content: NewContent<'_>,
) -> Result<(Node, Version, Vec<OutboxId>), AppError> {
    let NewContent {
        placement,
        blob,
        mime_type,
    } = content;
    let at = s.clock.now();
    let target = match &placement {
        Placement::NewFile { parent, .. } => parent.id,
        Placement::NewVersion { file } => file.id,
    };
    locks::ensure_writable(tx, ctx, target, at).await?;
    tx.blobs().add_refs(ctx.tenant, blob.id, 1).await?;
    let (node, version, pending) = match placement {
        Placement::NewFile { parent, name } => {
            let new = NewNode {
                id: NodeId::from_uuid(s.ids.next()),
                kind: NodeKind::File,
                name,
                created_by: ctx.subject.clone(),
                at,
            };
            let mut node = Node::child_of(&parent, new, s.settings.max_depth)?;
            let version = current_version(s, ctx, &mut node, (blob, mime_type), (1, at));
            tx.tree().insert(&node).await?;
            tx.versions().insert(&version).await?;
            let event = created_event(ctx, &node, &version).field("parent", parent.id.to_string());
            tx.events().append(&event).await?;
            let pending = enqueue_parents(tx, std::slice::from_ref(&node)).await?;
            (node, version, pending)
        }
        Placement::NewVersion { file } => {
            let mut node = file;
            let number = tx.versions().next_number(ctx.tenant, node.id).await?;
            let version = current_version(s, ctx, &mut node, (blob, mime_type), (number, at));
            node.touch(at);
            tx.versions().insert(&version).await?;
            tx.tree().update(&node).await?;
            tx.events()
                .append(&version_event(ctx, &node, &version))
                .await?;
            (node, version, Vec::new())
        }
    };
    pre_commit(s, &node, &version).await?;
    Ok((node, version, pending))
}

/// Version `number` of `node`, created `at`, made the node's current version.
fn current_version(
    s: &Services,
    ctx: &RequestContext,
    node: &mut Node,
    (blob, mime_type): (&Blob, &str),
    (number, at): (u32, Timestamp),
) -> Version {
    let version = Version {
        id: VersionId::from_uuid(s.ids.next()),
        tenant: ctx.tenant,
        node: node.id,
        number,
        blob: blob.id,
        size: blob.size,
        mime_type: mime_type.to_owned(),
        label: None,
        keep_forever: false,
        created_by: ctx.subject.clone(),
        created_at: at,
    };
    node.current_version = Some(version.id);
    node.size = version.size;
    node.mime_type = Some(version.mime_type.clone());
    version
}

fn created_event(ctx: &RequestContext, node: &Node, version: &Version) -> NewEvent {
    NewEvent::new(
        ctx.tenant,
        EventKind::FileCreated,
        Some(ctx.subject.clone()),
    )
    .node(node)
    .field("kind", node.kind.as_str())
    .field("name", node.name.as_str())
    .field("version", version.id.to_string())
    .field("size", version.size)
    .field("mime_type", version.mime_type.as_str())
}

fn version_event(ctx: &RequestContext, node: &Node, version: &Version) -> NewEvent {
    NewEvent::new(
        ctx.tenant,
        EventKind::VersionCreated,
        Some(ctx.subject.clone()),
    )
    .node(node)
    .field("version", version.id.to_string())
    .field("number", version.number)
    .field("size", version.size)
    .field("mime_type", version.mime_type.as_str())
}

/// The pre-commit extension point: phase 1 accepts every upload; a rejection rolls the commit
/// back and its reason is shown to the uploader.
async fn pre_commit(s: &Services, node: &Node, version: &Version) -> Result<(), AppError> {
    let check = PreCommit {
        tenant: node.tenant,
        node: node.id,
        version: version.id,
        name: node.name.as_str().to_owned(),
        mime_type: version.mime_type.clone(),
        size: version.size,
    };
    match s.hooks.pre_commit(&check).await? {
        Verdict::Accept => Ok(()),
        Verdict::Reject(reason) => Err(AppError::invalid(format!(
            "the upload was rejected: {reason}"
        ))),
    }
}

/// Removes a staging object or an uncommitted copy once it is no longer needed. Best effort:
/// a leftover object holds only ciphertext, and the expiry job removes a resumable upload's
/// again.
pub(super) async fn discard(store: &dyn BlobStore, key: &str) {
    // The commit's outcome matters more than a failed cleanup.
    let _ = store.delete(key).await;
}
