//! `x-amz-meta-*` and tags as the `s3.meta` and `s3.tags` documents (decision C11 of D-4a.6).

use std::collections::BTreeMap;

use rustdrive_domain::{Access, MetadataWriter, Namespace, NodeId, Protocol, Scope};
use serde_json::{Map, Value};

use crate::credentials::Principal;
use crate::error::{AppError, ErrorCode};
use crate::usecases::metadata::{
    Change, DeleteMetadata, WriteMetadata, delete_metadata, write_metadata,
};
use crate::usecases::{Services, access};

/// The namespace of `x-amz-meta-*`: `{"<name>": "<value>"}`, names lowercase without the
/// prefix, as S3 returns them.
pub const META_NAMESPACE: &str = "s3.meta";
/// The namespace of the object's tags: `{"<key>": "<value>"}`.
pub const TAGS_NAMESPACE: &str = "s3.tags";

/// What an S3 write sets on its object besides the content.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ObjectMetadata {
    pub meta: BTreeMap<String, String>,
    pub tags: BTreeMap<String, String>,
}

impl ObjectMetadata {
    /// As kept with a multipart upload until completion: one document per namespace.
    pub fn to_map(&self) -> Map<String, Value> {
        let mut map = Map::new();
        for (namespace, values) in self.documents() {
            if !values.is_empty() {
                map.insert(namespace.to_owned(), document(values));
            }
        }
        map
    }

    /// The metadata kept with a multipart upload; anything that is not a string is ignored.
    pub fn from_map(map: &Map<String, Value>) -> Self {
        Self {
            meta: strings(map.get(META_NAMESPACE)),
            tags: strings(map.get(TAGS_NAMESPACE)),
        }
    }

    fn documents(&self) -> [(&'static str, &BTreeMap<String, String>); 2] {
        [(META_NAMESPACE, &self.meta), (TAGS_NAMESPACE, &self.tags)]
    }
}

/// A document of string values.
pub(crate) fn document(values: &BTreeMap<String, String>) -> Value {
    Value::Object(
        values
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect(),
    )
}

/// The string values of a stored document.
pub(crate) fn strings(doc: Option<&Value>) -> BTreeMap<String, String> {
    doc.and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

/// Sets the documents of `node` after an S3 write replaced its content: each non-empty map
/// replaces its document; an empty one deletes the document a replaced file had
/// (`replaced`). Written as the S3 protocol, with `metadata.updated` events.
pub async fn apply_metadata(
    s: &Services,
    principal: &Principal,
    node: NodeId,
    replaced: bool,
    metadata: &ObjectMetadata,
) -> Result<(), AppError> {
    let writer = MetadataWriter::Protocol(Protocol::S3);
    for document in metadata.documents() {
        if replaced || !document.1.is_empty() {
            write_or_delete(s, principal, node, document, writer.clone()).await?;
        }
    }
    Ok(())
}

/// Replaces the namespace's document with `values`, or deletes it (if any) when there are
/// none.
async fn write_or_delete(
    s: &Services,
    principal: &Principal,
    node: NodeId,
    (namespace, values): (&str, &BTreeMap<String, String>),
    writer: MetadataWriter,
) -> Result<(), AppError> {
    let namespace = namespace.to_owned();
    if values.is_empty() {
        let cmd = DeleteMetadata {
            node,
            namespace,
            writer,
        };
        return absent_is_fine(delete_metadata(s, &principal.ctx, cmd, |_| Ok(())).await);
    }
    let cmd = WriteMetadata {
        node,
        namespace,
        writer,
        change: Change::Replace(document(values)),
    };
    write_metadata(s, &principal.ctx, cmd, |_| Ok(())).await?;
    Ok(())
}

/// The object's `s3.meta` and `s3.tags` (empty when it has none). Needs read access to `node`
/// (404 otherwise); the caller checks the credential scope.
pub async fn object_metadata(
    s: &Services,
    principal: &Principal,
    node: NodeId,
) -> Result<ObjectMetadata, AppError> {
    let ctx = &principal.ctx;
    ctx.require_scope(Scope::Read)?;
    access::authorize_node(s, ctx, node, Access::Read).await?;
    let mut tx = s.uow.begin().await?;
    let mut read = async |namespace: &str| {
        let namespace = Namespace::parse(namespace)?;
        let entry = tx.metadata().get(ctx.tenant, node, &namespace).await?;
        Ok::<_, AppError>(strings(entry.map(|e| e.doc.into_value()).as_ref()))
    };
    let meta = read(META_NAMESPACE).await?;
    let tags = read(TAGS_NAMESPACE).await?;
    Ok(ObjectMetadata { meta, tags })
}

/// Replaces the object's tags (`PutObjectTagging`); no tags deletes the document
/// (`DeleteObjectTagging`). Written as the S3 protocol.
pub async fn put_tags(
    s: &Services,
    principal: &Principal,
    node: NodeId,
    tags: BTreeMap<String, String>,
) -> Result<(), AppError> {
    let metadata = ObjectMetadata {
        meta: BTreeMap::new(),
        tags,
    };
    let writer = MetadataWriter::Protocol(Protocol::S3);
    write_or_delete(s, principal, node, (TAGS_NAMESPACE, &metadata.tags), writer).await
}

/// A document that was not there is already deleted.
fn absent_is_fine(result: Result<(), AppError>) -> Result<(), AppError> {
    match result {
        Err(err) if err.code() == ErrorCode::NotFound => Ok(()),
        other => other,
    }
}
