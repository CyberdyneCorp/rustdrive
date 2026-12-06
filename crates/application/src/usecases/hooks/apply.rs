//! The writes of accepted (pre-commit) or completed (post-commit) runs: metadata in
//! `hook.<name>` as `MetadataWriter::Hook`, existing labels, annotations on the run's version.
//!
//! [`check`] runs before a run's writes are accepted, in a short transaction: a write the
//! component could not make (a document that is too large or breaks the namespace's schema, an
//! unknown label, a malformed annotation) is a host-call error, so the run counts as `failed`
//! and nothing of it is written. [`apply`] then writes in the commit (or post-commit)
//! transaction, before the upload's own events. Every write is the hook's, not a person's: its
//! events carry no actor and its rows name the subject `hook:<name>`.

use rustdrive_domain::{
    Anchor, Annotation, AnnotationBody, AnnotationId, EventKind, HookName, LabelName, MetadataDoc,
    MetadataEntry, MetadataWriter, Namespace, NewEvent, Node, RunOutcome, SubjectId, TenantId,
    Version,
};
use serde_json::Value;

use super::pre_commit::HookWrites;
use crate::error::AppError;
use crate::ports::RunReport;
use crate::uow::Tx;
use crate::usecases::Services;

/// The subject hook `writes.hook` writes as.
fn subject(writes: &HookWrites) -> SubjectId {
    SubjectId::new(format!("hook:{}", writes.hook.as_str()))
}

/// `report` of hook `hook` with its writes checked in a short transaction: writes the
/// component could not make turn its decision into a `failed` run that writes nothing.
pub(crate) async fn screen(
    s: &Services,
    tenant: TenantId,
    hook: &HookName,
    report: RunReport,
) -> Result<RunReport, AppError> {
    let writes = HookWrites::of(hook, &report);
    let decided = matches!(report.outcome, RunOutcome::Accepted | RunOutcome::Completed);
    if !decided || writes.is_empty() {
        return Ok(report);
    }
    let mut tx = s.uow.begin().await?;
    let verdict = check(s, tx.as_mut(), tenant, &writes).await;
    drop(tx);
    Ok(match verdict? {
        Ok(()) => report,
        Err(error) => RunReport {
            error: Some(error),
            fuel: report.fuel,
            duration: report.duration,
            logs: report.logs,
            ..RunReport::ended(RunOutcome::Failed)
        },
    })
}

/// Why `writes` cannot be applied, as the error a run reports; `Ok` when every write is
/// valid. Reads only.
pub(crate) async fn check(
    s: &Services,
    tx: &mut dyn Tx,
    tenant: TenantId,
    writes: &HookWrites,
) -> Result<Result<(), String>, AppError> {
    if let Some(map) = &writes.metadata
        && let Err(reason) = check_metadata(s, tx, tenant, writes, map).await?
    {
        return Ok(Err(reason));
    }
    for name in &writes.labels {
        let known = match LabelName::parse(name.clone()) {
            Ok(label) => tx.labels().find_by_name(tenant, &label).await?.is_some(),
            Err(_) => false,
        };
        if !known {
            return Ok(Err(format!("add-label: no label is named {name:?}")));
        }
    }
    for annotation in &writes.annotations {
        if let Err(e) = Anchor::parse(&annotation.anchor) {
            return Ok(Err(format!("add-annotation: {e}")));
        }
        if let Err(e) = AnnotationBody::parse(annotation.body.clone()) {
            return Ok(Err(format!("add-annotation: {e}")));
        }
    }
    Ok(Ok(()))
}

async fn check_metadata(
    s: &Services,
    tx: &mut dyn Tx,
    tenant: TenantId,
    writes: &HookWrites,
    map: &serde_json::Map<String, Value>,
) -> Result<Result<(), String>, AppError> {
    let namespace = Namespace::of_hook(&writes.hook);
    let max = s.settings.metadata.max_doc_bytes;
    let doc = match MetadataDoc::parse(Value::Object(map.clone()), max) {
        Ok(doc) => doc,
        Err(e) => return Ok(Err(format!("set-metadata: {e}"))),
    };
    let Some(schema) = tx.metadata_schemas().latest(tenant, &namespace).await? else {
        return Ok(Ok(()));
    };
    if s.schemas.validate(&schema, &doc)?.is_empty() {
        Ok(Ok(()))
    } else {
        Ok(Err(format!(
            "set-metadata: the document breaks the schema of {namespace}"
        )))
    }
}

/// Applies `writes` to `node` and `version` in `tx`, before the transaction's other events.
/// A label deleted since [`check`] is left out.
pub(crate) async fn apply(
    s: &Services,
    tx: &mut dyn Tx,
    node: &Node,
    version: &Version,
    writes: &[HookWrites],
) -> Result<(), AppError> {
    for one in writes.iter().filter(|w| !w.is_empty()) {
        if let Some(map) = &one.metadata {
            write_metadata(s, tx, node, one, map).await?;
        }
        attach_labels(s, tx, node, one).await?;
        add_annotations(s, tx, node, version, one).await?;
    }
    Ok(())
}

async fn write_metadata(
    s: &Services,
    tx: &mut dyn Tx,
    node: &Node,
    writes: &HookWrites,
    map: &serde_json::Map<String, Value>,
) -> Result<(), AppError> {
    let namespace = Namespace::of_hook(&writes.hook);
    MetadataWriter::Hook(writes.hook.clone()).ensure_may_write(&namespace)?;
    let max = s.settings.metadata.max_doc_bytes;
    let doc = MetadataDoc::parse(Value::Object(map.clone()), max)?;
    let old = tx
        .metadata()
        .get_for_update(node.tenant, node.id, &namespace)
        .await?;
    let schema = tx
        .metadata_schemas()
        .latest(node.tenant, &namespace)
        .await?;
    let entry = MetadataEntry {
        tenant: node.tenant,
        node: node.id,
        namespace,
        doc,
        schema_version: schema.map(|s| s.version),
        revision: old
            .as_ref()
            .map_or_else(|| first_revision(s), |e| e.revision + 1),
        updated_by: subject(writes),
        updated_at: s.clock.now(),
    };
    tx.metadata().put(&entry).await?;
    let keys = MetadataDoc::changed_keys(old.as_ref().map(|e| &e.doc), Some(&entry.doc));
    let event = NewEvent::new(node.tenant, EventKind::MetadataUpdated, None)
        .node(node)
        .field("namespace", entry.namespace.as_str())
        .field("keys", keys);
    tx.events().append(&event).await?;
    Ok(())
}

/// A new document's first revision, drawn from a fresh ID like the metadata use case's.
fn first_revision(s: &Services) -> u64 {
    const MASK: u64 = (1 << 48) - 1;
    let (_, low) = s.ids.next().as_u64_pair();
    (low & MASK).max(1)
}

async fn attach_labels(
    s: &Services,
    tx: &mut dyn Tx,
    node: &Node,
    writes: &HookWrites,
) -> Result<(), AppError> {
    let by = subject(writes);
    for name in &writes.labels {
        let Ok(name) = LabelName::parse(name.clone()) else {
            continue;
        };
        let Some(label) = tx.labels().find_by_name(node.tenant, &name).await? else {
            continue;
        };
        let at = s.clock.now();
        if tx
            .labels()
            .attach(node.tenant, node.id, label.id, &by, at)
            .await?
        {
            let event = NewEvent::new(node.tenant, EventKind::MetadataUpdated, None)
                .node(node)
                .field("namespace", Namespace::SYSTEM_LABELS)
                .field("label", label.id.to_string())
                .field("change", "attached");
            tx.events().append(&event).await?;
        }
    }
    Ok(())
}

async fn add_annotations(
    s: &Services,
    tx: &mut dyn Tx,
    node: &Node,
    version: &Version,
    writes: &HookWrites,
) -> Result<(), AppError> {
    for write in &writes.annotations {
        let anchor = Anchor::parse(&write.anchor).map_err(rustdrive_domain::DomainError::from)?;
        let annotation = Annotation {
            id: AnnotationId::from_uuid(s.ids.next()),
            tenant: node.tenant,
            node: node.id,
            version: version.id,
            anchor,
            body: AnnotationBody::parse(write.body.clone())?,
            author: subject(writes),
            created_at: s.clock.now(),
            edited_at: None,
            resolution: None,
        };
        tx.annotations().insert(&annotation).await?;
        let event = NewEvent::new(node.tenant, EventKind::AnnotationCreated, None)
            .node(node)
            .field("annotation_id", annotation.id.to_string())
            .field("version_id", annotation.version.to_string())
            .field("anchor_type", annotation.anchor.kind());
        tx.events().append(&event).await?;
    }
    Ok(())
}
