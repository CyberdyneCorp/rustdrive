//! Replace, merge-patch and delete one namespace's document.

use rustdrive_domain::{
    Access, DomainError, MetadataDoc, MetadataEntry, MetadataWriter, Namespace, Node, NodeId,
    Protocol, Scope, TenantId,
};
use serde_json::{Map, Value};

use super::{parse_namespace, updated_event};
use crate::context::RequestContext;
use crate::error::AppError;
use crate::uow::Tx;
use crate::usecases::{Services, access, locks};

/// How a write changes the document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// The whole new document (`PUT`).
    Replace(Value),
    /// An RFC 7396 merge patch (`PATCH`); a missing document is patched as `{}`.
    Merge(Value),
}

/// A write of one namespace's document on one node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteMetadata {
    pub node: NodeId,
    pub namespace: String,
    /// Who writes: decides which namespaces may be written (decision C3).
    pub writer: MetadataWriter,
    pub change: Change,
}

/// A deletion of one namespace's document on one node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteMetadata {
    pub node: NodeId,
    pub namespace: String,
    pub writer: MetadataWriter,
}

/// Stores the changed document in one transaction and appends `metadata.updated`.
///
/// `precondition` sees the current document (`None` when there is none) under its row lock,
/// before anything changes: the HTTP layer's `If-Match`. Fails with `invalid_request` for a
/// malformed namespace, `not_found` when the caller cannot read the node, `forbidden` without
/// `write` or for a namespace the writer does not own, `conflict` while the node is in the
/// trash, then `invalid_request` for a document that is not a JSON object, `payload_too_large`
/// above `metadata.max_doc_bytes` (checked on the merged document), and `schema_violation` when
/// the namespace's latest schema rejects the new document. A failure leaves the stored document
/// as it was.
pub async fn write_metadata<F>(
    s: &Services,
    ctx: &RequestContext,
    cmd: WriteMetadata,
    precondition: F,
) -> Result<MetadataEntry, AppError>
where
    F: Fn(Option<&MetadataEntry>) -> Result<(), AppError> + Send + Sync,
{
    let max = s.settings.metadata.max_doc_bytes;
    let namespace = parse_namespace(&cmd.namespace)?;
    authorize_write(s, ctx, cmd.node, &namespace, &cmd.writer).await?;

    let mut tx = s.uow.begin().await?;
    let node = lock_live_node(tx.as_mut(), ctx.tenant, cmd.node).await?;
    honor_dav_locks(s, tx.as_mut(), ctx, &node, &namespace).await?;
    let old = tx
        .metadata()
        .get_for_update(ctx.tenant, cmd.node, &namespace)
        .await?;
    precondition(old.as_ref())?;
    let doc = new_doc(&cmd.change, old.as_ref(), max)?;
    let schema_version = validate(s, tx.as_mut(), ctx.tenant, &namespace, &doc).await?;
    let entry = MetadataEntry {
        tenant: ctx.tenant,
        node: cmd.node,
        namespace,
        doc,
        schema_version,
        revision: old
            .as_ref()
            .map_or_else(|| first_revision(s), |e| e.revision + 1),
        updated_by: ctx.subject.clone(),
        updated_at: s.clock.now(),
    };
    tx.metadata().put(&entry).await?;
    let event = updated_event(
        ctx,
        &node,
        &entry.namespace,
        old.as_ref().map(|e| &e.doc),
        Some(&entry.doc),
    );
    tx.events().append(&event).await?;
    tx.commit().await?;
    Ok(entry)
}

/// Deletes one namespace's document in one transaction and appends `metadata.updated` naming
/// every key it held.
///
/// `precondition` sees the current document as in [`write_metadata`], before the missing
/// document's `not_found`. Fails like [`write_metadata`], and with `not_found` when the node has
/// no such document.
pub async fn delete_metadata<F>(
    s: &Services,
    ctx: &RequestContext,
    cmd: DeleteMetadata,
    precondition: F,
) -> Result<(), AppError>
where
    F: Fn(Option<&MetadataEntry>) -> Result<(), AppError> + Send + Sync,
{
    let id = cmd.node;
    let namespace = parse_namespace(&cmd.namespace)?;
    authorize_write(s, ctx, id, &namespace, &cmd.writer).await?;

    let mut tx = s.uow.begin().await?;
    let node = lock_live_node(tx.as_mut(), ctx.tenant, id).await?;
    honor_dav_locks(s, tx.as_mut(), ctx, &node, &namespace).await?;
    let old = tx
        .metadata()
        .get_for_update(ctx.tenant, id, &namespace)
        .await?;
    precondition(old.as_ref())?;
    let old = old.ok_or_else(AppError::not_found)?;
    tx.metadata().delete(ctx.tenant, id, &namespace).await?;
    let event = updated_event(ctx, &node, &namespace, Some(&old.doc), None);
    tx.events().append(&event).await?;
    tx.commit().await
}

/// `write` on the node (404 or 403, recorded), then the namespace write rule (403).
async fn authorize_write(
    s: &Services,
    ctx: &RequestContext,
    node: NodeId,
    namespace: &Namespace,
    writer: &MetadataWriter,
) -> Result<(), AppError> {
    ctx.require_scope(Scope::Write)?;
    access::authorize_node(s, ctx, node, Access::Write).await?;
    Ok(writer.ensure_may_write(namespace)?)
}

/// The revision a new document starts at: drawn from a fresh ID instead of 1, so a document
/// deleted and written again does not repeat the revisions, hence the `ETag`s, of the deleted
/// one, which a client may still hold (C5). Only equality and `+ 1` are ever used; 48 bits leave
/// room for increments within a `bigint`.
fn first_revision(s: &Services) -> u64 {
    const MASK: u64 = (1 << 48) - 1;
    let (_, low) = s.ids.next().as_u64_pair();
    (low & MASK).max(1)
}

/// The node, locked until the transaction ends so writes of its documents are serialized (two
/// first writes of a namespace cannot both start a new document); `not_found` when it is gone or
/// quarantined, `conflict` while it is in the trash.
async fn lock_live_node(tx: &mut dyn Tx, tenant: TenantId, id: NodeId) -> Result<Node, AppError> {
    let node = tx
        .tree()
        .get_for_update(tenant, id)
        .await?
        .ok_or_else(AppError::not_found)?;
    if node.is_trashed() {
        return Err(DomainError::TrashState.into());
    }
    Ok(node)
}

/// `dav.props` is part of the WebDAV resource, so a lock of someone else on the node blocks its
/// writes like a content write (decision C14 of D-4a.6); other namespaces ignore locks.
async fn honor_dav_locks(
    s: &Services,
    tx: &mut dyn Tx,
    ctx: &RequestContext,
    node: &Node,
    namespace: &Namespace,
) -> Result<(), AppError> {
    if Protocol::owning(namespace) != Some(Protocol::Dav) {
        return Ok(());
    }
    locks::ensure_writable(tx, ctx, node.id, s.clock.now()).await
}

/// The document `change` makes of `old`: the replacement, or the patch merged into the current
/// document (`{}` when there is none). Either is checked whole against the size limit.
fn new_doc(
    change: &Change,
    old: Option<&MetadataEntry>,
    max: usize,
) -> Result<MetadataDoc, AppError> {
    let doc = match (change, old) {
        (Change::Replace(value), _) => MetadataDoc::parse(value.clone(), max)?,
        (Change::Merge(patch), Some(entry)) => entry.doc.merged(patch, max)?,
        (Change::Merge(patch), None) => {
            MetadataDoc::parse(Value::Object(Map::new()), max)?.merged(patch, max)?
        }
    };
    Ok(doc)
}

/// Validates `doc` against the namespace's latest schema; returns that schema's version, or
/// `None` when the namespace has no schema.
async fn validate(
    s: &Services,
    tx: &mut dyn Tx,
    tenant: TenantId,
    namespace: &Namespace,
    doc: &MetadataDoc,
) -> Result<Option<u32>, AppError> {
    let Some(schema) = tx.metadata_schemas().latest(tenant, namespace).await? else {
        return Ok(None);
    };
    let violations = s.schemas.validate(&schema, doc)?;
    if violations.is_empty() {
        Ok(Some(schema.version))
    } else {
        Err(AppError::schema_violation(violations))
    }
}
