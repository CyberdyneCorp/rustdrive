//! The commit shared by simple and resumable uploads: blob, version, node and event in the
//! caller's transaction, after the pre-commit hooks accepted the version
//! ([`crate::usecases::hooks::pre_commit`], which each upload path calls before it begins the
//! transaction).

use rustdrive_domain::{
    Blob, EventKind, NewEvent, NewNode, Node, NodeKind, NodeName, Timestamp, Version,
};

use super::target::Placement;
use crate::content::{Charge, reference_version};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::outbox::tuples::enqueue_parents;
use crate::ports::BlobStore;
use crate::ports::OutboxId;
use crate::quota::Meter;
use crate::uow::Tx;
use crate::usecases::hooks::pre_commit::Accepted;
use crate::usecases::hooks::{apply, post_commit};
use crate::usecases::{Services, locks};

/// What a commit adds.
pub(super) struct NewContent<'a> {
    pub placement: Placement,
    pub blob: &'a Blob,
    pub mime_type: &'a str,
    /// What the pre-commit hooks accepted: the IDs they saw and their writes.
    pub accepted: &'a Accepted,
    /// How the version's bytes count (quotas Q10): checked for an upload without a
    /// reservation, settled for a resumable session's commit.
    pub charge: Charge<'a>,
}

/// Adds a version referencing `content.blob` (one more reference, its bytes counted per
/// `content.charge`), makes it the current version of a new or existing file with the IDs the
/// pre-commit hooks saw, applies the hooks' writes, appends the event and enqueues the
/// post-commit hooks. A WebDAV lock of someone else on the file (or, for a new file, its
/// folder) is 423 `locked`; a checked charge past the tenant's limit or the uploader's cap is
/// 507 `quota_exceeded`. A new file's `parent` relationship is enqueued; the caller commits and
/// delivers it.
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
        accepted,
        charge,
    } = content;
    let at = s.clock.now();
    let target = match &placement {
        Placement::NewFile { parent, .. } => parent.id,
        Placement::NewVersion { file } => file.id,
    };
    locks::ensure_writable(tx, ctx, target, at).await?;
    let content = (blob, mime_type, accepted, charge);
    let (node, version, pending) = match placement {
        Placement::NewFile { parent, name } => {
            insert_file(s, ctx, tx, (parent, name), content, at).await?
        }
        Placement::NewVersion { file } => {
            let (node, version) = insert_version(s, ctx, tx, file, content, at).await?;
            (node, version, Vec::new())
        }
    };
    post_commit::enqueue(s, tx, &node, &version).await?;
    Ok((node, version, pending))
}

/// A blob and its type, with what the pre-commit hooks accepted and how its bytes count.
type Accepting<'a> = (&'a Blob, &'a str, &'a Accepted, Charge<'a>);

/// Counts `version`: its bytes against its creator, one more reference to its blob.
async fn account(
    s: &Services,
    ctx: &RequestContext,
    tx: &mut dyn Tx,
    version: &Version,
    charge: Charge<'_>,
) -> Result<(), AppError> {
    let meter = Meter::new(
        &s.settings.quotas.levels,
        Some(&ctx.subject),
        version.created_at,
    );
    reference_version(tx, meter, version, charge).await
}

/// Inserts the new file `name` in `parent` with its first version.
async fn insert_file(
    s: &Services,
    ctx: &RequestContext,
    tx: &mut dyn Tx,
    (parent, name): (Node, NodeName),
    (blob, mime_type, accepted, charge): Accepting<'_>,
    at: Timestamp,
) -> Result<(Node, Version, Vec<OutboxId>), AppError> {
    let new = NewNode {
        id: accepted.node_id,
        kind: NodeKind::File,
        name,
        created_by: ctx.subject.clone(),
        at,
    };
    let mut node = Node::child_of(&parent, new, s.settings.max_depth)?;
    let version = current_version(ctx, &mut node, (blob, mime_type), (accepted, 1, at));
    tx.tree().insert(&node).await?;
    tx.versions().insert(&version).await?;
    account(s, ctx, tx, &version, charge).await?;
    apply::apply(s, tx, &node, &version, &accepted.writes).await?;
    let event = created_event(ctx, &node, &version).field("parent", parent.id.to_string());
    tx.events().append(&event).await?;
    let pending = enqueue_parents(tx, std::slice::from_ref(&node)).await?;
    Ok((node, version, pending))
}

/// Adds the next version of `file` and makes it current.
async fn insert_version(
    s: &Services,
    ctx: &RequestContext,
    tx: &mut dyn Tx,
    file: Node,
    (blob, mime_type, accepted, charge): Accepting<'_>,
    at: Timestamp,
) -> Result<(Node, Version), AppError> {
    let mut node = file;
    let number = tx.versions().next_number(ctx.tenant, node.id).await?;
    let version = current_version(ctx, &mut node, (blob, mime_type), (accepted, number, at));
    node.touch(at);
    tx.versions().insert(&version).await?;
    account(s, ctx, tx, &version, charge).await?;
    tx.tree().update(&node).await?;
    apply::apply(s, tx, &node, &version, &accepted.writes).await?;
    tx.events()
        .append(&version_event(ctx, &node, &version))
        .await?;
    Ok((node, version))
}

/// Version `number` of `node`, with the ID the hooks saw, created `at`, made the node's
/// current version.
fn current_version(
    ctx: &RequestContext,
    node: &mut Node,
    (blob, mime_type): (&Blob, &str),
    (accepted, number, at): (&Accepted, u32, Timestamp),
) -> Version {
    let version = Version {
        id: accepted.version_id,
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

/// Removes a staging object or an uncommitted copy once it is no longer needed. Best effort:
/// a leftover object holds only ciphertext, and the expiry job removes a resumable upload's
/// again.
pub(super) async fn discard(store: &dyn BlobStore, key: &str) {
    // The commit's outcome matters more than a failed cleanup.
    let _ = store.delete(key).await;
}
